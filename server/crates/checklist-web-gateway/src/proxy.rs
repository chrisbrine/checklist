mod dispatch;
mod media;
mod page;
pub(crate) use dispatch::{Receipt, dispatch};
pub(crate) use media::OBJECT_AUTHORITY;

use axum::{
    body::Body,
    http::{HeaderValue, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use tokio::{sync::Semaphore, time::timeout};
use tokio_util::sync::CancellationToken;

use crate::{
    Result,
    admission::{self, ReadRequest, Route},
    config::Config,
    identity::{Access, Identity},
    sessions::{Session, Sessions},
    stream::{self, StreamLease},
    upstream::{self, AuthFailure, Upstream},
};

const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const BAD_GATEWAY: StatusCode = StatusCode::BAD_GATEWAY;

pub(crate) struct Gateway {
    pub(crate) config: Config,
    pub(crate) stopping: CancellationToken,
    edge: Vec<u8>,
    api: Arc<Upstream>,
    identity: Arc<Identity>,
    sessions: Sessions,
    streams: Arc<Semaphore>,
    media: Option<media::Proxy>,
}

impl Gateway {
    pub(crate) fn new(
        config: Config,
        edge: Vec<u8>,
        api: Upstream,
        identity: Identity,
    ) -> Result<Self> {
        let media = media::Proxy::new(&config)?;
        Ok(Self {
            config,
            edge,
            api: Arc::new(api),
            identity: Arc::new(identity),
            sessions: Sessions::default(),
            streams: Arc::new(Semaphore::new(16)),
            stopping: CancellationToken::new(),
            media,
        })
    }

    async fn handle(&self, request: &Parts, receipt: &mut Receipt) -> Result<Response, StatusCode> {
        admission::edge(&request.headers, &self.config, &self.edge)?;
        if self.stopping.is_cancelled() {
            return Err(UNAVAILABLE);
        }
        if !admission::target_valid(&request.uri) {
            return Err(StatusCode::FORBIDDEN);
        }
        if request.uri.path() == admission::HEALTH_PATH {
            receipt.route = "ready";
            return self.ready(request).await;
        }
        if request.uri.path().starts_with(media::PREFIX) {
            receipt.route = "media";
            return self.serve_media(request, receipt).await;
        }
        let read = admission::read(
            &request.method,
            &request.uri,
            &request.headers,
            &self.config,
        )?;
        receipt.route = read.route.label();
        if matches!(read.route, Route::Session) {
            return self.establish(read.cookie, receipt);
        }
        let events = matches!(read.route, Route::Events);
        let session = self
            .sessions
            .get(read.cookie, &self.config.expected_login, !events)?;
        if events {
            return self.events(read, session, receipt).await;
        }
        self.page(read, session, receipt).await
    }

    async fn ready(&self, request: &Parts) -> Result<Response, StatusCode> {
        if request.method != Method::GET || request.uri.query().is_some() {
            return Err(StatusCode::NOT_FOUND);
        }
        timeout(upstream::REQUEST_TIME, self.verify_upstream())
            .await
            .map_err(|_| UNAVAILABLE)??;
        Ok(StatusCode::NO_CONTENT.into_response())
    }

    async fn verify_upstream(&self) -> Result<(), StatusCode> {
        let access = self
            .identity
            .access(&self.api)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let probe_id = crate::wire::random::<16>().map_err(|_| UNAVAILABLE)?;
        let read = ReadRequest {
            route: Route::Projects,
            path: "/v1/projects",
            query: Vec::new(),
            cookie: None,
            last_event_id: None,
            validator: None,
            byte_limit: upstream::PAGE_BYTES,
            received_text: false,
        };
        let reply = self.send(&read, &probe_id, &access).await?;
        if reply.status() != StatusCode::OK
            || !upstream::content_type(reply.headers(), "application/json")
        {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    fn establish(
        &self,
        cookie: Option<&str>,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let (token, session) = self
            .sessions
            .establish(cookie, &self.config.expected_login)?;
        let body = serde_json::json!({"data":{"csrf_token":session.csrf}}).to_string();
        receipt.bytes = body.len();
        let mut response = typed_response("application/json", body.into(), false);
        let mut value = HeaderValue::from_str(&token).map_err(|_| UNAVAILABLE)?;
        value.set_sensitive(true);
        response
            .headers_mut()
            .insert("x-checklist-set-session-token", value);
        Ok(response)
    }

    async fn page(
        &self,
        read: ReadRequest<'_>,
        session: Arc<Session>,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let call = self.fetch_page(&read, &session, receipt);
        tokio::select! {
            biased;
            _ = self.stopping.cancelled() => Err(UNAVAILABLE),
            _ = session.revoked.cancelled() => Err(StatusCode::UNAUTHORIZED),
            _result = timeout(upstream::REQUEST_TIME, call) => _result.map_err(|_| BAD_GATEWAY)?,
        }
    }

    async fn fetch_page(
        &self,
        read: &ReadRequest<'_>,
        session: &Session,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let access = self.access(session).await?;
        let reply = self.send(read, &session.upstream_id, &access).await?;
        page::response(read, session, receipt, reply).await
    }

    async fn events(
        &self,
        read: ReadRequest<'_>,
        session: Arc<Session>,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let lease = self.reserve(&session)?;
        let expiry = receipt.started + stream::LIFE;
        let connect = async {
            let access = self.access(&session).await?;
            let expires = expiry.min(session.expiry()).min(access.expires);
            let reply =
                tokio::time::timeout_at(expires, self.send(&read, &session.upstream_id, &access))
                    .await
                    .map_err(|_| BAD_GATEWAY)??;
            Ok::<_, StatusCode>((reply, expires))
        };
        let (reply, expires) = tokio::select! {
            biased;
            _ = self.stopping.cancelled() => return Err(UNAVAILABLE),
            _ = session.revoked.cancelled() => return Err(StatusCode::UNAUTHORIZED),
            _result = timeout(upstream::REQUEST_TIME, connect) => _result.map_err(|_| BAD_GATEWAY)??,
        };
        require_content(&reply, &session, "text/event-stream")?;
        receipt.deferred = true;
        let body = stream::body(
            reply,
            lease,
            self.stopping.clone(),
            session.revoked.clone(),
            expires,
            receipt.clone(),
        );
        Ok(typed_response("text/event-stream", body, true))
    }

    fn reserve(&self, session: &Session) -> Result<StreamLease, StatusCode> {
        let full = StatusCode::TOO_MANY_REQUESTS;
        let global = self.streams.clone().try_acquire_owned().map_err(|_| full)?;
        let per_session = session
            .streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| full)?;
        Ok(StreamLease {
            _global: global,
            _session: per_session,
        })
    }

    async fn access(&self, session: &Session) -> Result<Access, StatusCode> {
        self.identity
            .access(&self.api)
            .await
            .map_err(|error| match error {
                AuthFailure::Refused => failure(session, StatusCode::UNAUTHORIZED),
                AuthFailure::Unavailable(_) => UNAVAILABLE,
            })
    }

    async fn send(
        &self,
        read: &ReadRequest<'_>,
        session_id: &str,
        access: &Access,
    ) -> Result<reqwest::Response, StatusCode> {
        let events = matches!(read.route, Route::Events);
        let mut request = self
            .api
            .browser_request(Method::GET, read.path, &read.query, session_id)
            .bearer_auth(&access.token)
            .header(
                header::ACCEPT,
                if events {
                    "text/event-stream"
                } else if read.received_text {
                    "text/plain"
                } else {
                    "application/json"
                },
            );
        if let Some(cursor) = read.last_event_id {
            request = request.header("last-event-id", cursor);
        }
        if let Some(validator) = read.validator {
            request = request.header(header::IF_NONE_MATCH, validator);
        }
        request.send().await.map_err(|_| BAD_GATEWAY)
    }
}

fn typed_response(mime: &'static str, body: Body, stream: bool) -> Response {
    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    if stream {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-transform"),
        );
    }
    response
}

fn require_content(
    reply: &reqwest::Response,
    session: &Session,
    mime: &str,
) -> Result<(), StatusCode> {
    if !reply.status().is_success() {
        return Err(failure(session, reply.status()));
    }
    if reply.status() != StatusCode::OK || !upstream::content_type(reply.headers(), mime) {
        return Err(BAD_GATEWAY);
    }
    Ok(())
}

fn failure(session: &Session, status: StatusCode) -> StatusCode {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            session.revoked.cancel();
            status
        }
        StatusCode::NOT_FOUND | StatusCode::CONFLICT | StatusCode::TOO_MANY_REQUESTS => status,
        status if status.is_server_error() => UNAVAILABLE,
        _ => BAD_GATEWAY,
    }
}
