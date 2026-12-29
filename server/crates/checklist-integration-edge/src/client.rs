//! Typed private internal bridge client for `checklist-server` -> `checklist-integration-edge` (§7.2).
mod refresh;

use std::{sync::Arc, time::Duration};

use checklist_domain::identity::Digest;
use checklist_integration_core::{ATTACHMENT_MAX_BYTES, DownloadedAttachment};
use reqwest::{Client, Method, Url, header::CONTENT_TYPE};
use ring::digest;
use serde::{Serialize, de::DeserializeOwned};
use time::OffsetDateTime;

use crate::auth::{BridgeSecret, EDGE_SIGNATURE_HEADER, EDGE_TIMESTAMP_HEADER};
use crate::egress::read_bounded_bytes;
use crate::error::{EdgeClientError, EgressError};
use crate::protocol::{
    ATTACHMENT_MEDIA_TYPE_HEADER, ATTACHMENT_SHA256_HEADER, ConsumeHandleRequest,
    ConsumeHandleResponse, EdgeExecuteRequest, EdgeExecuteResponse, EdgeHealthResponse,
    EdgeOperation, ManagedAttachmentTarget, ProvisionWebhookSecretRequest,
    ProvisionWebhookSecretResponse, ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_HEALTH,
    ROUTE_REFRESH_OAUTH, ROUTE_STAGE_CREDENTIAL, ROUTE_WEBHOOK_SECRET_PROVISION,
    ROUTE_WEBHOOK_VERIFY, RefreshOAuthRequest, RefreshOAuthResponse, StageCredentialRequest,
    StageCredentialResponse, VerifyWebhookNudgeRequest, VerifyWebhookNudgeResponse,
    parse_edge_refusal,
};
pub use crate::protocol::{
    CredentialRotationStore, RotatedCiphertextUpdate, RotationFuture, StoredCiphertext,
};
pub(crate) use crate::protocol::{
    base_http_client_builder, parse_ca_pem_bundle, parse_internal_url, simple_edge_error,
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
#[derive(Clone)]
pub struct IntegrationEdgeClient {
    base_url: Url,
    bridge_secret: BridgeSecret,
    client: Client,
    pub(super) rotation_store: Option<Arc<dyn CredentialRotationStore>>,
}
impl IntegrationEdgeClient {
    pub fn new(config: EdgeClientConfig) -> Result<Self, EdgeClientError> {
        let base_url = parse_internal_url(&config.base_url, false).ok_or(
            EdgeClientError::InvalidConfig("edge URL must use https or loopback http"),
        )?;
        let mut builder = base_http_client_builder(config.connect_timeout)
            .timeout(config.request_timeout)
            .https_only(base_url.scheme() == "https");
        if let Some(pem) = &config.fleet_ca_pem {
            let certs = parse_ca_pem_bundle(pem).ok_or(EdgeClientError::InvalidConfig(
                "invalid Fleet CA PEM bundle",
            ))?;
            builder = builder.tls_certs_only(certs);
        }
        let client = builder
            .build()
            .map_err(|_| EdgeClientError::InvalidConfig("failed to build edge HTTP client"))?;
        Ok(Self {
            base_url,
            bridge_secret: config.bridge_secret,
            client,
            rotation_store: None,
        })
    }
    pub fn with_rotation_store(mut self, store: Arc<dyn CredentialRotationStore>) -> Self {
        self.rotation_store = Some(store);
        self
    }
    pub fn without_rotation_store(&self) -> Self {
        let mut cloned = self.clone();
        cloned.rotation_store = None;
        cloned
    }
    pub async fn health(&self) -> Result<EdgeHealthResponse, EdgeClientError> {
        self.send_signed::<(), _>(Method::GET, ROUTE_HEALTH, None)
            .await
    }
    bridge_post_methods! {
        pub async fn stage_credential(&self, req: &StageCredentialRequest) -> StageCredentialResponse => ROUTE_STAGE_CREDENTIAL;
        pub async fn consume_handle(&self, req: &ConsumeHandleRequest) -> ConsumeHandleResponse => ROUTE_CONSUME_HANDLE;
        pub async fn refresh_oauth(&self, req: &RefreshOAuthRequest) -> RefreshOAuthResponse => ROUTE_REFRESH_OAUTH;
        pub async fn provision_webhook_secret(&self, req: &ProvisionWebhookSecretRequest) -> ProvisionWebhookSecretResponse => ROUTE_WEBHOOK_SECRET_PROVISION;
        pub async fn verify_webhook_nudge(&self, req: &VerifyWebhookNudgeRequest) -> VerifyWebhookNudgeResponse => ROUTE_WEBHOOK_VERIFY;
    }
    pub async fn execute(
        &self,
        req: &EdgeExecuteRequest,
    ) -> Result<EdgeExecuteResponse, EdgeClientError> {
        self.execute_with_refresh(req).await
    }
    pub async fn download_attachment_bytes(
        &self,
        req: &EdgeExecuteRequest,
        max_bytes: u64,
    ) -> Result<(DownloadedAttachment, Vec<u8>), EdgeClientError> {
        self.download_with_refresh(req, max_bytes).await
    }
    pub(super) async fn execute_once(
        &self,
        req: &EdgeExecuteRequest,
    ) -> Result<EdgeExecuteResponse, EdgeClientError> {
        self.send_signed(Method::POST, ROUTE_EXECUTE, Some(req))
            .await
    }
    pub(super) async fn download_attachment_once(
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
