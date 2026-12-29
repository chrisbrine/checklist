use super::{BAD_GATEWAY, request::Range};
use crate::{
    upstream::{self, Upstream},
    wire,
};
use axum::http::{HeaderValue, Method, StatusCode, header};
use checklist_domain::browser_media::{self as media, Selector};
use reqwest::{RequestBuilder, Response};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply<T> {
    data: T,
}

pub(super) struct Control<'a> {
    pub api: &'a Arc<Upstream>,
    pub session: &'a str,
    pub token: &'a str,
}

impl Control<'_> {
    pub(super) fn post(&self, path: &str, data: &impl serde::Serialize) -> RequestBuilder {
        self.request(Method::POST, path, &[])
            .body(serialize(data))
            .header(header::CONTENT_TYPE, "application/json")
    }

    pub(super) async fn lease(
        &self,
        selector: &Selector,
        range: Option<Range>,
    ) -> Result<Value, StatusCode> {
        let request = match selector {
            Selector::ProjectIcon {
                project_id,
                object_id,
                object_version,
                sha256,
            } => self.request(
                Method::GET,
                &format!("/v1/projects/{project_id}/icon/lease"),
                &[
                    ("object_id".into(), object_id.clone()),
                    ("object_version".into(), object_version.to_string()),
                    ("sha256".into(), sha256.clone()),
                ],
            ),
            _ => self.lease_command(selector, range),
        };
        upstream_json(request).await
    }

    fn lease_command(&self, selector: &Selector, range: Option<Range>) -> RequestBuilder {
        let mut data = serde_json::to_value(selector).expect("serializable media selection");
        data.as_object_mut()
            .expect("object selector")
            .remove("kind");
        if let Some(range) = range {
            data["offset"] = json!(range.start);
            data["length"] = json!(range.length());
        }
        let path = if matches!(selector, Selector::MediaOriginal { .. }) {
            data["representation"] = json!("lease");
            media::ORIGINAL
        } else {
            media::ATTACHMENT
        };
        self.post(path, &data)
    }

    fn request(&self, method: Method, path: &str, query: &[(String, String)]) -> RequestBuilder {
        self.api
            .browser_request(method, path, query, self.session)
            .bearer_auth(self.token)
    }
}

fn serialize(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("serializable private media request")
}

pub(super) async fn upstream_json<T: DeserializeOwned>(
    request: RequestBuilder,
) -> Result<T, StatusCode> {
    let reply = request.send().await.map_err(|_| BAD_GATEWAY)?;
    success(&reply, "application/json")?;
    let bytes = upstream::read_body(reply, 16 * 1024)
        .await
        .map_err(|_| BAD_GATEWAY)?;
    Ok(wire::decode::<Reply<T>>(&bytes)
        .map_err(|_| BAD_GATEWAY)?
        .data)
}

pub(super) fn success(reply: &Response, content_type: &str) -> Result<(), StatusCode> {
    match reply.status() {
        StatusCode::OK if upstream::content_type(reply.headers(), content_type) => Ok(()),
        status @ (StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND
        | StatusCode::PAYLOAD_TOO_LARGE
        | StatusCode::TOO_MANY_REQUESTS
        | StatusCode::SERVICE_UNAVAILABLE) => Err(status),
        _ => Err(BAD_GATEWAY),
    }
}

pub(super) struct Guard {
    api: Arc<Upstream>,
    queue: Arc<Semaphore>,
    session: String,
    request: media::Release,
    secret: HeaderValue,
}

impl Guard {
    pub(super) fn install(
        control: &Control<'_>,
        queue: &Arc<Semaphore>,
        issuer: &str,
        project: &str,
        lease: &Value,
    ) -> Result<Self, StatusCode> {
        let hold_id = lease["hold_id"]
            .as_str()
            .filter(|value| wire::canonical_id(value))
            .ok_or(BAD_GATEWAY)?;
        let raw = lease["release_secret"]
            .as_str()
            .filter(|value| wire::opaque(value, 32))
            .ok_or(BAD_GATEWAY)?;
        let mut secret = HeaderValue::from_str(raw).map_err(|_| BAD_GATEWAY)?;
        secret.set_sensitive(true);
        Ok(Self {
            api: control.api.clone(),
            queue: queue.clone(),
            session: control.session.into(),
            secret,
            request: media::Release {
                issuer_id: issuer.into(),
                project_id: project.into(),
                hold_id: hold_id.into(),
            },
        })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let queue = self.queue.clone();
        let request = self
            .api
            .browser_request(Method::POST, media::RELEASE, &[], &self.session)
            .header(header::CONTENT_TYPE, "application/json")
            .header(media::RELEASE_SECRET, self.secret.clone())
            .body(serialize(&self.request));
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            warn_release("no_runtime");
            return;
        };
        handle.spawn(async move {
            run_release(queue, request).await;
        });
    }
}

fn warn_release(outcome: &'static str) {
    tracing::warn!(route = "media-release", outcome);
}

async fn run_release(queue: Arc<Semaphore>, request: RequestBuilder) {
    let Ok(Ok(_slot)) = timeout(Duration::from_secs(10), queue.acquire_owned()).await else {
        warn_release("queue_timeout");
        return;
    };
    match timeout(Duration::from_secs(2), release_request(request)).await {
        Ok(true) => {}
        Ok(false) => warn_release("failed"),
        Err(_) => warn_release("timeout"),
    }
}

async fn release_request(request: RequestBuilder) -> bool {
    let retry = request.try_clone();
    if send_release_once(request).await {
        return true;
    }
    let Some(retry) = retry else {
        return false;
    };
    tokio::time::sleep(Duration::from_millis(250)).await;
    send_release_once(retry).await
}

async fn send_release_once(request: RequestBuilder) -> bool {
    let Ok(reply) = request.send().await else {
        return false;
    };
    let status = reply.status();
    let _ = upstream::drain_body(reply, 4096).await;
    status.is_success() || status == StatusCode::NOT_FOUND
}
