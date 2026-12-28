//! Typed private internal bridge client for `checklist-server` -> `checklist-integration-edge` (§7.2).

use std::net::IpAddr;
use std::time::Duration;

use checklist_domain::identity::Digest;
use checklist_integration_core::{ATTACHMENT_MAX_BYTES, DownloadedAttachment};
use reqwest::{
    Certificate, Client, ClientBuilder, Method, Url, header::CONTENT_TYPE, redirect::Policy,
};
use ring::digest;
use serde::{Serialize, de::DeserializeOwned};
use time::OffsetDateTime;

use crate::auth::{BridgeSecret, EDGE_SIGNATURE_HEADER, EDGE_TIMESTAMP_HEADER};
use crate::egress::read_bounded_bytes;
use crate::error::{EdgeClientError, EgressError};
use crate::protocol::{
    ATTACHMENT_MEDIA_TYPE_HEADER, ATTACHMENT_SHA256_HEADER, ConsumeHandleRequest,
    ConsumeHandleResponse, EdgeErrorBody, EdgeErrorEnvelope, EdgeExecuteRequest,
    EdgeExecuteResponse, EdgeHealthResponse, EdgeOperation, ManagedAttachmentTarget,
    ProvisionWebhookSecretRequest, ProvisionWebhookSecretResponse, ROUTE_CONSUME_HANDLE,
    ROUTE_EXECUTE, ROUTE_HEALTH, ROUTE_STAGE_CREDENTIAL, ROUTE_WEBHOOK_SECRET_PROVISION,
    ROUTE_WEBHOOK_VERIFY, StageCredentialRequest, StageCredentialResponse,
    VerifyWebhookNudgeRequest, VerifyWebhookNudgeResponse,
};

const MAX_BRIDGE_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BRIDGE_ERROR_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug)]
pub struct EdgeClientConfig {
    pub base_url: String,
    pub bridge_secret: BridgeSecret,
    pub fleet_ca_pem: Option<Vec<u8>>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl EdgeClientConfig {
    pub fn new(base_url: impl Into<String>, bridge_secret: BridgeSecret) -> Self {
        Self {
            base_url: base_url.into(),
            bridge_secret,
            fleet_ca_pem: None,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(60),
        }
    }
}

macro_rules! bridge_post_methods {
    ($(pub async fn $name:ident(&self, req: &$req:ty) -> $resp:ty => $route:expr;)*) => {$(
        pub async fn $name(&self, req: &$req) -> Result<$resp, EdgeClientError> {
            self.send_signed(Method::POST, $route, Some(req)).await
        }
    )*};
}

/// Authenticated HTTP client calling `checklist-integration-edge` over the private bridge.
#[derive(Clone)]
pub struct IntegrationEdgeClient {
    base_url: Url,
    bridge_secret: BridgeSecret,
    client: Client,
}

impl IntegrationEdgeClient {
    pub fn new(config: EdgeClientConfig) -> Result<Self, EdgeClientError> {
        let base_url = parse_internal_url(&config.base_url, false).map_err(|()| {
            EdgeClientError::InvalidConfig("edge URL must use https or loopback http")
        })?;
        let mut builder = base_http_client_builder(config.connect_timeout)
            .timeout(config.request_timeout)
            .https_only(base_url.scheme() == "https");
        if let Some(pem) = &config.fleet_ca_pem {
            let certs = parse_ca_pem_bundle(pem)
                .map_err(|()| EdgeClientError::InvalidConfig("invalid Fleet CA PEM bundle"))?;
            builder = builder.tls_certs_only(certs);
        }
        let client = builder
            .build()
            .map_err(|_| EdgeClientError::InvalidConfig("failed to build edge HTTP client"))?;
        Ok(Self {
            base_url,
            bridge_secret: config.bridge_secret,
            client,
        })
    }

    pub async fn health(&self) -> Result<EdgeHealthResponse, EdgeClientError> {
        self.send_signed::<(), _>(Method::GET, ROUTE_HEALTH, None)
            .await
    }

    bridge_post_methods! {
        pub async fn stage_credential(&self, req: &StageCredentialRequest) -> StageCredentialResponse => ROUTE_STAGE_CREDENTIAL;
        pub async fn consume_handle(&self, req: &ConsumeHandleRequest) -> ConsumeHandleResponse => ROUTE_CONSUME_HANDLE;
        pub async fn execute(&self, req: &EdgeExecuteRequest) -> EdgeExecuteResponse => ROUTE_EXECUTE;
        pub async fn provision_webhook_secret(&self, req: &ProvisionWebhookSecretRequest) -> ProvisionWebhookSecretResponse => ROUTE_WEBHOOK_SECRET_PROVISION;
        pub async fn verify_webhook_nudge(&self, req: &VerifyWebhookNudgeRequest) -> VerifyWebhookNudgeResponse => ROUTE_WEBHOOK_VERIFY;
    }

    pub async fn download_attachment_bytes(
        &self,
        req: &EdgeExecuteRequest,
        max_bytes: u64,
    ) -> Result<(DownloadedAttachment, Vec<u8>), EdgeClientError> {
        let EdgeOperation::DownloadAttachment {
            attachment,
            destination: ManagedAttachmentTarget::BridgeResponse,
            ..
        } = &req.operation
        else {
            return Err(EdgeClientError::InvalidConfig("requires BridgeResponse"));
        };
        let resp = self
            .send_signed_raw(Method::POST, ROUTE_EXECUTE, Some(req))
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let err = read_bridge_bytes(resp, MAX_BRIDGE_ERROR_BYTES).await?;
            return Err(parse_edge_refusal(status.as_u16(), &err));
        }
        let hdr = |k| {
            resp.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let header_sha = hdr(ATTACHMENT_SHA256_HEADER).ok_or(EdgeClientError::InvalidResponse)?;
        let header_media = hdr(ATTACHMENT_MEDIA_TYPE_HEADER).filter(|v| !v.is_empty());
        let bytes = read_bridge_bytes(resp, max_bytes.min(ATTACHMENT_MAX_BYTES)).await?;
        let computed = Digest::from_slice(digest::digest(&digest::SHA256, &bytes).as_ref())
            .map_err(|_| EdgeClientError::InvalidResponse)?
            .to_string();
        if computed != header_sha {
            return Err(EdgeClientError::InvalidResponse);
        }
        let meta = DownloadedAttachment {
            filename: attachment.filename.clone(),
            media_type: header_media.or_else(|| attachment.media_type.clone()),
            bytes_written: bytes.len() as u64,
            sha256_hex: Some(computed),
        };
        Ok((meta, bytes))
    }

    async fn send_signed_raw<Req: Serialize>(
        &self,
        method: Method,
        raw_path: &str,
        body: Option<&Req>,
    ) -> Result<reqwest::Response, EdgeClientError> {
        let payload = match body {
            Some(v) => serde_json::to_vec(v)
                .map_err(|_| EdgeClientError::InvalidConfig("failed to serialize request"))?,
            None => Vec::new(),
        };
        let ts = OffsetDateTime::now_utc().unix_timestamp();
        let sig = self
            .bridge_secret
            .sign_request(method.as_str(), raw_path, ts, &payload);
        let mut url = self.base_url.clone();
        url.set_path(raw_path);
        let mut req = self
            .client
            .request(method, url)
            .header(EDGE_TIMESTAMP_HEADER, ts.to_string())
            .header(EDGE_SIGNATURE_HEADER, sig);
        if body.is_some() {
            req = req.header(CONTENT_TYPE, "application/json").body(payload);
        }
        req.send()
            .await
            .map_err(|_| EdgeClientError::TransportUnavailable)
    }

    async fn send_signed<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        method: Method,
        raw_path: &str,
        body: Option<&Req>,
    ) -> Result<Resp, EdgeClientError> {
        let resp = self.send_signed_raw(method, raw_path, body).await?;
        let status = resp.status();
        let bytes = read_bridge_bytes(resp, MAX_BRIDGE_RESPONSE_BYTES).await?;
        if !status.is_success() {
            return Err(parse_edge_refusal(status.as_u16(), &bytes));
        }
        serde_json::from_slice(&bytes).map_err(|_| EdgeClientError::InvalidResponse)
    }
}

async fn read_bridge_bytes(resp: reqwest::Response, max: u64) -> Result<Vec<u8>, EdgeClientError> {
    read_bounded_bytes(resp, max).await.map_err(|e| match e {
        EgressError::ResponseTooLarge { .. } => EdgeClientError::ResponseTooLarge,
        _ => EdgeClientError::TransportUnavailable,
    })
}

pub(crate) fn parse_internal_url(raw: &str, allow_query: bool) -> Result<Url, ()> {
    let url = Url::parse(raw).map_err(|_| ())?;
    let loopback = url.host_str().is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    });
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !scheme_ok
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || (!allow_query && url.query().is_some())
        || url.fragment().is_some()
    {
        return Err(());
    }
    Ok(url)
}

pub(crate) fn parse_ca_pem_bundle(pem: &[u8]) -> Result<Vec<Certificate>, ()> {
    let certs = Certificate::from_pem_bundle(pem).map_err(|_| ())?;
    (!certs.is_empty()).then_some(certs).ok_or(())
}

pub(crate) fn base_http_client_builder(connect_timeout: Duration) -> ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(connect_timeout)
}

pub(crate) fn simple_edge_error(code: &str, msg: &str, cid: &str) -> EdgeErrorBody {
    EdgeErrorBody {
        code: code.to_owned(),
        reason_code: None,
        missing_permissions: Vec::new(),
        retry_after_at: None,
        message: msg.to_owned(),
        correlation_id: cid.to_owned(),
    }
}

fn parse_edge_refusal(status: u16, bytes: &[u8]) -> EdgeClientError {
    let err = serde_json::from_slice::<EdgeErrorEnvelope>(bytes)
        .map(|env| env.error)
        .unwrap_or_else(|_| simple_edge_error("EDGE_REFUSED", "edge refused request", ""));
    EdgeClientError::EdgeRefused {
        status,
        code: err.code,
        reason_code: err.reason_code,
        missing_permissions: err.missing_permissions,
        retry_after_at: err.retry_after_at,
        message: err.message,
    }
}
