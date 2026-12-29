//! Platform-generic owner HTTP, signed command, SSE, and object transfer transport over
//! `checklist-client-transport`, pinned strictly to `AppConfig::server_origin`.

use crate::config::{AppConfig, UpdateStream, WindowGeometry};
use crate::error::{DesktopError, DesktopResult};
use crate::key_store::OwnerKeyStore;
use crate::transport_requests::{
    build_checked, build_command_body, parse_owner_bearer, parse_signed_transfer_url,
    split_api_path,
};
use checklist_client_transport::health::Trust;
use checklist_client_transport::http::{Clients, origin_request, read_json, send, with_json};
use checklist_client_transport::sse::Sse;
use checklist_domain::identity::{Digest, Envelope, encode_secret};
use checklist_wire::browser_write::{LARGE_COMMAND_BODY_LIMIT, is_owner_command_method};
use reqwest::header::{self, HeaderValue};
use reqwest::{Method, Request, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

/// Maximum SSE frame size accepted from `/v1/events` by desktop clients.
pub const DESKTOP_SSE_FRAME_LIMIT: usize = 256 * 1024;

/// Typed inputs for constructing or executing an owner command over `DesktopTransport`.
#[derive(Clone)]
pub struct OwnerCommandInput<'a> {
    pub method: &'a str,
    pub command_id: Uuid,
    pub project_id: Option<&'a str>,
    pub args: &'a Value,
    pub envelope: Option<&'a Envelope>,
}

/// Sanitized HTTP response returned from `DesktopTransport` reads and commands.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TransportReply {
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub content_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Origin-pinned desktop client wrapping `checklist-client-transport` and an `OwnerKeyStore`.
#[derive(Clone)]
pub struct DesktopTransport {
    config: AppConfig,
    origin_url: Url,
    clients: Clients,
    key_store: Arc<dyn OwnerKeyStore>,
    access_header: Option<HeaderValue>,
}

impl DesktopTransport {
    pub fn new(
        config: AppConfig,
        trust: &Trust<'_>,
        key_store: Arc<dyn OwnerKeyStore>,
        access_token: Option<&str>,
    ) -> DesktopResult<Self> {
        config.validate()?;
        let origin_url = config.parsed_origin()?;
        let clients = Clients::new(trust, true)?;
        let access_header = access_token.map(parse_owner_bearer).transpose()?;
        Ok(Self {
            config,
            origin_url,
            clients,
            key_store,
            access_header,
        })
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn origin(&self) -> &str {
        self.config.origin()
    }

    pub fn key_store(&self) -> &Arc<dyn OwnerKeyStore> {
        &self.key_store
    }

    pub fn key_fingerprint(&self) -> DesktopResult<Digest> {
        self.key_store.public_key_fingerprint()
    }

    pub(crate) fn set_update_stream(&mut self, stream: UpdateStream) {
        self.config = self.config.with_update_stream(stream);
    }

    pub(crate) fn set_window(&mut self, geometry: WindowGeometry) -> DesktopResult<()> {
        self.config = self.config.with_window(geometry)?;
        Ok(())
    }

    /// Build a pinned-origin HTTP GET request with optional `If-None-Match` ETag revalidation.
    pub fn build_read_request(
        &self,
        path_and_query: &str,
        validator: Option<&str>,
    ) -> DesktopResult<Request> {
        let (segments, query) = split_api_path(path_and_query)?;
        let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
        let mut builder =
            origin_request(&self.clients.pooled, &self.origin_url, Method::GET, &refs, &query);
        builder = self.attach_auth(builder);
        if let Some(etag) = validator.filter(|tag| !tag.is_empty()) {
            let value = HeaderValue::from_str(etag)
                .map_err(|_| DesktopError::InvalidProtocol("invalid ETag validator"))?;
            builder = builder.header(header::IF_NONE_MATCH, value);
        }
        build_checked(builder, &self.origin_url)
    }

    /// Build a pinned-origin owner command POST (no 4-command cap), optionally signing a challenge envelope.
    pub fn build_command_request(&self, input: &OwnerCommandInput<'_>) -> DesktopResult<Request> {
        if !is_owner_command_method(input.method) {
            return Err(DesktopError::ScopeDenied("unsupported owner command method"));
        }
        if input.command_id.is_nil() {
            return Err(DesktopError::InvalidProtocol("command_id cannot be nil"));
        }
        let body = build_command_body(input)?;
        let mut builder = origin_request(
            &self.clients.single_use,
            &self.origin_url,
            Method::POST,
            &["v1", "commands", input.method],
            &[],
        )
        .header("checklist-command-id", input.command_id.to_string());
        builder = self.attach_auth(builder);
        builder = self.attach_owner_signature(builder, input)?;
        let builder = with_json(builder, &body)?;
        build_checked(builder, &self.origin_url)
    }

    /// Build a pinned-origin `/v1/events` SSE request with optional `Last-Event-ID`.
    pub fn build_sse_request(&self, last_event_id: Option<&str>) -> DesktopResult<Request> {
        let mut builder = origin_request(
            &self.clients.pooled,
            &self.origin_url,
            Method::GET,
            &["v1", "events"],
            &[],
        )
        .header(header::ACCEPT, "text/event-stream");
        builder = self.attach_auth(builder);
        if let Some(cursor) = last_event_id.filter(|value| !value.is_empty()) {
            let mut value = HeaderValue::from_str(cursor)
                .map_err(|_| DesktopError::InvalidProtocol("invalid SSE cursor"))?;
            value.set_sensitive(true);
            builder = builder.header("last-event-id", value);
        }
        build_checked(builder, &self.origin_url)
    }

    /// Build a bounded managed-object PUT request against a server-signed HTTPS transfer URL.
    pub fn build_upload_request(
        &self,
        signed_upload_url: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> DesktopResult<Request> {
        let url = parse_signed_transfer_url(signed_upload_url)?;
        if bytes.len() > LARGE_COMMAND_BODY_LIMIT {
            return Err(DesktopError::InvalidProtocol("upload exceeds desktop limit"));
        }
        let mime = HeaderValue::from_str(content_type)
            .map_err(|_| DesktopError::InvalidProtocol("invalid upload content type"))?;
        self.clients
            .object
            .put(url)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "no-store")
            .body(bytes)
            .build()
            .map_err(|_| DesktopError::InvalidProtocol("failed to construct upload request"))
    }

    /// Build a managed-object GET request against a server-signed HTTPS transfer URL.
    pub fn build_download_request(
        &self,
        signed_download_url: &str,
        range: Option<&str>,
    ) -> DesktopResult<Request> {
        let url = parse_signed_transfer_url(signed_download_url)?;
        let mut builder = self
            .clients
            .object
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CACHE_CONTROL, "no-store");
        if let Some(spec) = range.filter(|value| !value.is_empty()) {
            let value = HeaderValue::from_str(spec)
                .map_err(|_| DesktopError::InvalidProtocol("invalid byte range header"))?;
            builder = builder.header(header::RANGE, value);
        }
        builder
            .build()
            .map_err(|_| DesktopError::InvalidProtocol("failed to construct download request"))
    }

    /// Execute a pinned-origin read and return status, ETag, and JSON body (or empty body on 304).
    pub async fn read(
        &self,
        path_and_query: &str,
        validator: Option<&str>,
    ) -> DesktopResult<TransportReply> {
        let request = self.build_read_request(path_and_query, validator)?;
        self.execute_json_request(request, true).await
    }

    /// Execute a pinned-origin owner command through the single-use client.
    pub async fn execute_command(
        &self,
        input: &OwnerCommandInput<'_>,
    ) -> DesktopResult<TransportReply> {
        let request = self.build_command_request(input)?;
        self.execute_json_request(request, false).await
    }

    /// Open a pinned-origin `/v1/events` SSE stream wrapped in `checklist-client-transport::sse::Sse`.
    pub async fn connect_events(&self, last_event_id: Option<&str>) -> DesktopResult<Sse> {
        let request = self.build_sse_request(last_event_id)?;
        let builder = RequestBuilder::from_parts(self.clients.pooled.clone(), request);
        let response = send(builder).await?;
        if !response.status().is_success() {
            return Err(DesktopError::Transport(
                checklist_client_transport::Error::Http(response.status()),
            ));
        }
        Ok(Sse::new(response, DESKTOP_SSE_FRAME_LIMIT)?)
    }

    async fn execute_json_request(
        &self,
        request: Request,
        pooled: bool,
    ) -> DesktopResult<TransportReply> {
        let client = if pooled {
            self.clients.pooled.clone()
        } else {
            self.clients.single_use.clone()
        };
        let response = send(RequestBuilder::from_parts(client, request)).await?;
        let status = response.status();
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if status == StatusCode::NOT_MODIFIED {
            return Ok(TransportReply {
                status: status.as_u16(),
                etag,
                content_type: "application/json".to_owned(),
                body: None,
            });
        }
        let value = read_json(response).await?;
        Ok(TransportReply {
            status: status.as_u16(),
            etag,
            content_type: "application/json".to_owned(),
            body: Some(value.to_string()),
        })
    }

    fn attach_auth(&self, builder: RequestBuilder) -> RequestBuilder {
        match &self.access_header {
            Some(header) => builder.header(header::AUTHORIZATION, header.clone()),
            None => builder,
        }
    }

    fn attach_owner_signature(
        &self,
        builder: RequestBuilder,
        input: &OwnerCommandInput<'_>,
    ) -> DesktopResult<RequestBuilder> {
        let Some(envelope) = input.envelope else {
            return Ok(builder);
        };
        if envelope.origin != self.origin()
            || envelope.method != input.method
            || envelope.command_id != input.command_id
            || envelope.project_id.as_deref() != input.project_id
        {
            return Err(DesktopError::InvalidProtocol(
                "signing envelope does not match command target",
            ));
        }
        let signature = self.key_store.sign_envelope(envelope)?;
        let encoded = encode_secret(signature.as_bytes());
        let mut sig_header = HeaderValue::from_str(&encoded)
            .map_err(|_| DesktopError::KeyStore("invalid signature header"))?;
        sig_header.set_sensitive(true);
        Ok(builder
            .header("x-checklist-owner-signature", sig_header)
            .header("x-checklist-owner-challenge", envelope.challenge_id.to_string()))
    }
}
