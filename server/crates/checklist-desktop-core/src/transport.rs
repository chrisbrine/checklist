//! Platform-generic owner HTTP, signed command, and SSE transport over
//! `checklist-client-transport`, pinned strictly to `AppConfig::origin` and `transfer_origins`.

use crate::api_path::parse_api_path;
use crate::config::{AppConfig, UpdateStream, WindowGeometry};
use crate::error::{DesktopError, DesktopResult};
use crate::key_store::OwnerKeyStore;
use crate::transport_requests::{
    SignatureBinding, attach_admission, attach_owner_signature, build_checked,
    build_flat_command_body, parse_owner_bearer,
};
use checklist_client_transport::health::Trust;
use checklist_client_transport::http::{Clients, origin_request, read_json, send, with_json};
use checklist_client_transport::sse::Sse;
use checklist_domain::identity::{Digest, Envelope};
use checklist_wire::browser_write::{is_owner_command_method, owner_http_write_method};
use reqwest::header::{self, HeaderValue};
use reqwest::{Method, Request, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

/// Maximum SSE frame size accepted from `/v1/events` by desktop clients.
pub const DESKTOP_SSE_FRAME_LIMIT: usize = 256 * 1024;

/// Typed inputs for constructing or executing a native `POST /v1/commands/{method}` owner command.
#[derive(Clone)]
pub struct OwnerCommandInput<'a> {
    pub method: &'a str,
    pub command_id: Uuid,
    pub project_id: Option<&'a str>,
    pub args: &'a Value,
    pub admission_proof: Option<&'a str>,
    pub envelope: Option<&'a Envelope>,
}

/// Typed inputs for constructing or executing an admitted non-`/v1/commands/*` owner POST route.
#[derive(Clone)]
pub struct OwnerHttpWriteInput<'a> {
    pub path: &'a str,
    pub command_id: Uuid,
    pub project_id: Option<&'a str>,
    pub args: &'a Value,
    pub admission_proof: Option<&'a str>,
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
    pub(crate) config: AppConfig,
    pub(crate) origin_url: Url,
    pub(crate) clients: Clients,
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

    pub(crate) fn set_transfer_origins(&mut self, origins: Vec<String>) -> DesktopResult<()> {
        self.config = self.config.with_transfer_origins(origins)?;
        Ok(())
    }

    /// Build a pinned-origin HTTP GET request with optional `If-None-Match` ETag revalidation.
    pub fn build_read_request(
        &self,
        path_and_query: &str,
        validator: Option<&str>,
    ) -> DesktopResult<Request> {
        let parsed = parse_api_path(path_and_query)?;
        let refs: Vec<&str> = parsed.segments.iter().map(String::as_str).collect();
        let mut builder = origin_request(
            &self.clients.pooled,
            &self.origin_url,
            Method::GET,
            &refs,
            &parsed.query,
        );
        builder = self.attach_auth(builder);
        if let Some(etag) = validator.filter(|tag| !tag.is_empty()) {
            let value = HeaderValue::from_str(etag)
                .map_err(|_| DesktopError::InvalidProtocol("invalid ETag validator"))?;
            builder = builder.header(header::IF_NONE_MATCH, value);
        }
        build_checked(builder, &self.origin_url)
    }

    /// Build a pinned-origin native `POST /v1/commands/{method}` request with flat JSON args,
    /// optional `checklist-command-admission`, and verified P-256 owner signature headers.
    pub fn build_command_request(&self, input: &OwnerCommandInput<'_>) -> DesktopResult<Request> {
        if !is_owner_command_method(input.method) {
            return Err(DesktopError::ScopeDenied(
                "unsupported owner command method",
            ));
        }
        if input.command_id.is_nil() {
            return Err(DesktopError::InvalidProtocol("command_id cannot be nil"));
        }
        let body = build_flat_command_body(input.method, input.project_id, input.args)?;
        let binding = SignatureBinding {
            method: input.method,
            command_id: input.command_id,
            project_id: input.project_id,
            args: input.args,
        };
        self.build_signed_post(
            &["v1", "commands", input.method],
            &body,
            &binding,
            input.admission_proof,
            input.envelope,
        )
    }

    /// Build a pinned-origin POST request for an admitted non-`/v1/commands/*` owner HTTP route.
    pub fn build_http_write_request(
        &self,
        input: &OwnerHttpWriteInput<'_>,
    ) -> DesktopResult<Request> {
        let Some((wire_method, _)) = owner_http_write_method(input.path) else {
            return Err(DesktopError::ScopeDenied(
                "unsupported owner HTTP write route",
            ));
        };
        if input.command_id.is_nil() {
            return Err(DesktopError::InvalidProtocol("command_id cannot be nil"));
        }
        let parsed = parse_api_path(input.path)?;
        if !parsed.query.is_empty() {
            return Err(DesktopError::ScopeDenied(
                "owner HTTP write route must not have query",
            ));
        }
        let body = build_flat_command_body(wire_method, input.project_id, input.args)?;
        let refs: Vec<&str> = parsed.segments.iter().map(String::as_str).collect();
        let binding = SignatureBinding {
            method: wire_method,
            command_id: input.command_id,
            project_id: input.project_id,
            args: input.args,
        };
        self.build_signed_post(
            &refs,
            &body,
            &binding,
            input.admission_proof,
            input.envelope,
        )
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

    /// Execute a pinned-origin non-`/v1/commands/*` owner HTTP write through the single-use client.
    pub async fn execute_http_write(
        &self,
        input: &OwnerHttpWriteInput<'_>,
    ) -> DesktopResult<TransportReply> {
        let request = self.build_http_write_request(input)?;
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
        Ok(Sse::new(response, DESKTOP_SSE_FRAME_LIMIT)?.with_heartbeats())
    }

    fn build_signed_post(
        &self,
        segments: &[&str],
        body: &Value,
        binding: &SignatureBinding<'_>,
        admission_proof: Option<&str>,
        envelope: Option<&Envelope>,
    ) -> DesktopResult<Request> {
        let mut builder = origin_request(
            &self.clients.single_use,
            &self.origin_url,
            Method::POST,
            segments,
            &[],
        )
        .header("checklist-command-id", binding.command_id.to_string());
        builder = self.attach_auth(builder);
        builder = attach_admission(builder, admission_proof)?;
        builder = attach_owner_signature(
            builder,
            self.origin(),
            self.key_store.as_ref(),
            binding,
            envelope,
        )?;
        build_checked(with_json(builder, body)?, &self.origin_url)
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

    pub(crate) fn attach_auth(&self, builder: RequestBuilder) -> RequestBuilder {
        match &self.access_header {
            Some(header) => builder.header(header::AUTHORIZATION, header.clone()),
            None => builder,
        }
    }
}
