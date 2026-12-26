//! Typed private internal bridge client for `checklist-server` -> `checklist-integration-edge` (§7.2).

use std::net::IpAddr;
use std::time::Duration;

use reqwest::{
    Certificate, Client, ClientBuilder, Method, Url, header::CONTENT_TYPE, redirect::Policy,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use time::OffsetDateTime;

use crate::auth::{BridgeSecret, EDGE_SIGNATURE_HEADER, EDGE_TIMESTAMP_HEADER};
use crate::egress::read_bounded_bytes;
use crate::error::{EdgeClientError, EgressError};
use crate::protocol::{
    ConsumeHandleRequest, ConsumeHandleResponse, EdgeErrorEnvelope, EdgeExecuteRequest,
    EdgeExecuteResponse, EdgeHealthResponse, ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_HEALTH,
    ROUTE_STAGE_CREDENTIAL, StageCredentialRequest, StageCredentialResponse,
};

const MAX_BRIDGE_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

/// Configuration for connecting to `checklist-integration-edge` over the private bridge.
#[derive(Clone, Debug)]
pub struct EdgeClientConfig {
    pub base_url: String,
    pub bridge_secret: BridgeSecret,
    pub fleet_ca_pem: Option<Vec<u8>>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl EdgeClientConfig {
    /// Construct a client configuration with standard 10s connect and 60s request timeouts.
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

/// Authenticated HTTP client calling `checklist-integration-edge` over the private bridge.
/// Never contacts the public internet and holds zero credential decryption keys.
#[derive(Clone)]
pub struct IntegrationEdgeClient {
    base_url: Url,
    bridge_secret: BridgeSecret,
    client: Client,
}

impl IntegrationEdgeClient {
    /// Create a private bridge client targeting `config.base_url`.
    pub fn new(config: EdgeClientConfig) -> Result<Self, EdgeClientError> {
        let base_url = parse_internal_url(&config.base_url, false).map_err(|()| {
            EdgeClientError::InvalidConfig(
                "integration edge URL must use https (or loopback http for local fixtures)",
            )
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

    /// Call `GET /internal/integration-edge/health`.
    pub async fn health(&self) -> Result<EdgeHealthResponse, EdgeClientError> {
        self.send_signed::<(), EdgeHealthResponse>(Method::GET, ROUTE_HEALTH, None)
            .await
    }

    /// Call `POST /internal/integration-edge/stage-credential`.
    pub async fn stage_credential(
        &self,
        req: &StageCredentialRequest,
    ) -> Result<StageCredentialResponse, EdgeClientError> {
        self.send_signed(Method::POST, ROUTE_STAGE_CREDENTIAL, Some(req))
            .await
    }

    /// Call `POST /internal/integration-edge/consume-handle`.
    pub async fn consume_handle(
        &self,
        req: &ConsumeHandleRequest,
    ) -> Result<ConsumeHandleResponse, EdgeClientError> {
        self.send_signed(Method::POST, ROUTE_CONSUME_HANDLE, Some(req))
            .await
    }

    /// Call `POST /internal/integration-edge/execute`.
    pub async fn execute(
        &self,
        req: &EdgeExecuteRequest,
    ) -> Result<EdgeExecuteResponse, EdgeClientError> {
        self.send_signed(Method::POST, ROUTE_EXECUTE, Some(req))
            .await
    }

    async fn send_signed<Req, Resp>(
        &self,
        method: Method,
        raw_path: &str,
        body: Option<&Req>,
    ) -> Result<Resp, EdgeClientError>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
    {
        let payload = match body {
            Some(value) => serde_json::to_vec(value)
                .map_err(|_| EdgeClientError::InvalidConfig("failed to serialize request"))?,
            None => Vec::new(),
        };
        let timestamp = OffsetDateTime::now_utc().unix_timestamp();
        let signature =
            self.bridge_secret
                .sign_request(method.as_str(), raw_path, timestamp, &payload);
        let mut url = self.base_url.clone();
        url.set_path(raw_path);
        let mut req_builder = self
            .client
            .request(method, url)
            .header(EDGE_TIMESTAMP_HEADER, timestamp.to_string())
            .header(EDGE_SIGNATURE_HEADER, signature);
        if body.is_some() {
            req_builder = req_builder
                .header(CONTENT_TYPE, "application/json")
                .body(payload);
        }
        let response = req_builder
            .send()
            .await
            .map_err(|_| EdgeClientError::TransportUnavailable)?;
        let status = response.status();
        let bytes = read_bounded_bytes(response, MAX_BRIDGE_RESPONSE_BYTES)
            .await
            .map_err(|err| match err {
                EgressError::ResponseTooLarge { .. } => EdgeClientError::ResponseTooLarge,
                _ => EdgeClientError::TransportUnavailable,
            })?;
        if !status.is_success() {
            return Err(parse_edge_refusal(status.as_u16(), &bytes));
        }
        serde_json::from_slice(&bytes).map_err(|_| EdgeClientError::InvalidResponse)
    }
}

/// Parse an internal Fleet/bridge service URL (https, or loopback http for local fixtures).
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

/// Parse a non-empty PEM CA certificate bundle.
pub(crate) fn parse_ca_pem_bundle(pem: &[u8]) -> Result<Vec<Certificate>, ()> {
    let certs = Certificate::from_pem_bundle(pem).map_err(|_| ())?;
    if certs.is_empty() {
        return Err(());
    }
    Ok(certs)
}

/// Shared hardened `reqwest::ClientBuilder` for edge HTTP clients.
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

fn parse_edge_refusal(status: u16, bytes: &[u8]) -> EdgeClientError {
    match serde_json::from_slice::<EdgeErrorEnvelope>(bytes) {
        Ok(env) => EdgeClientError::EdgeRefused {
            status,
            code: env.error.code,
            reason_code: env.error.reason_code,
            missing_permissions: env.error.missing_permissions,
            retry_after_at: env.error.retry_after_at,
            message: env.error.message,
        },
        Err(_) => EdgeClientError::EdgeRefused {
            status,
            code: "EDGE_REFUSED".to_owned(),
            reason_code: None,
            missing_permissions: Vec::new(),
            retry_after_at: None,
            message: "integration edge refused request".to_owned(),
        },
    }
}
