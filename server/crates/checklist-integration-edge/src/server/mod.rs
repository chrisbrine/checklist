//! Private HTTP/TLS server and core service coordinator for `checklist-integration-edge`.

mod app_flow;
mod attachment;
mod dispatch;
mod handlers;
mod http_io;

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use checklist_integration_core::{IntegrationProviderManifest, IntegrationProviderRegistry};
use reqwest::Client;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::BridgeSecret;
use crate::config::{TlsPaths, read_private_file, read_public_pem_file};
use crate::credentials::{
    ConsumeHandleInput, CredentialHandleStore, HandleBinding, IntegrationKeyRing, SecretString,
    StagedSecretInput,
};
use crate::egress::EgressHttpClient;
use crate::error::{EdgeError, KeyFileError};
use crate::protocol::{
    ConsumeHandleRequest, ConsumeHandleResponse, EdgeExecuteRequest, EdgeExecuteResponse,
    EdgeHealthResponse, ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_HEALTH, ROUTE_HEALTH_LIVE,
    ROUTE_HEALTH_READY, ROUTE_STAGE_CREDENTIAL, StageCredentialRequest, StageCredentialResponse,
    StageMethodKind, encode_ciphertext_b64,
};
use crate::rate_limit::RateLimitScheduler;
use crate::vault::VaultSecretResolver;
pub use app_flow::{
    AppFlowExchangeContext, AppFlowExchangeResult, AppFlowExchanger, AppFlowFuture,
    JsonAppFlowExchanger,
};

const MAX_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// Construction parts for `EdgeService`.
pub struct EdgeServiceParts {
    pub server_id: Uuid,
    pub store_incarnation: Uuid,
    pub key_ring: IntegrationKeyRing,
    pub bridge_secret: BridgeSecret,
    pub registry: Arc<IntegrationProviderRegistry>,
    pub egress: Arc<EgressHttpClient>,
    pub rate_limiter: Arc<RateLimitScheduler>,
    pub vault: Option<Arc<dyn VaultSecretResolver>>,
    pub app_flow_exchangers: BTreeMap<String, Arc<dyn AppFlowExchanger>>,
    pub internal_ca_pem: Option<Vec<u8>>,
}

/// Core runtime state backing the private `checklist-integration-edge` HTTP server.
pub struct EdgeService {
    pub(crate) server_id: Uuid,
    pub(crate) store_incarnation: Uuid,
    pub(crate) key_ring: IntegrationKeyRing,
    pub(crate) bridge_secret: BridgeSecret,
    pub(crate) handle_store: CredentialHandleStore,
    pub(crate) registry: Arc<IntegrationProviderRegistry>,
    pub(crate) egress: Arc<EgressHttpClient>,
    pub(crate) rate_limiter: Arc<RateLimitScheduler>,
    pub(crate) vault: Option<Arc<dyn VaultSecretResolver>>,
    pub(crate) app_flow_exchangers: BTreeMap<String, Arc<dyn AppFlowExchanger>>,
    pub(crate) internal_upload_client: Client,
    ready: AtomicBool,
}

impl EdgeService {
    /// Construct a new `EdgeService` with isolated internal upload client (Fleet CA only).
    pub fn new(parts: EdgeServiceParts) -> Result<Self, EdgeError> {
        let internal_upload_client =
            http_io::build_internal_upload_client(parts.internal_ca_pem.as_deref())?;
        Ok(Self {
            server_id: parts.server_id,
            store_incarnation: parts.store_incarnation,
            key_ring: parts.key_ring,
            bridge_secret: parts.bridge_secret,
            handle_store: CredentialHandleStore::new(),
            registry: parts.registry,
            egress: parts.egress,
            rate_limiter: parts.rate_limiter,
            vault: parts.vault,
            app_flow_exchangers: parts.app_flow_exchangers,
            internal_upload_client,
            ready: AtomicBool::new(true),
        })
    }

    /// True while the edge is ready to serve requests (false while draining).
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// Transition readiness to draining before graceful shutdown.
    pub fn start_draining(&self) {
        self.ready.store(false, Ordering::Release);
    }

    /// Build the exact-route `axum::Router` for the private server<->edge bridge.
    pub fn router(service: Arc<Self>) -> Router {
        Router::new()
            .route(ROUTE_HEALTH_LIVE, get(handlers::handle_health_live))
            .route(ROUTE_HEALTH_READY, get(handlers::handle_health_ready))
            .route(ROUTE_HEALTH, get(handlers::handle_internal_health))
            .route(
                ROUTE_STAGE_CREDENTIAL,
                post(handlers::handle_stage_credential),
            )
            .route(ROUTE_CONSUME_HANDLE, post(handlers::handle_consume_handle))
            .route(ROUTE_EXECUTE, post(handlers::handle_execute))
            .fallback(handlers::handle_not_found)
            .layer(DefaultBodyLimit::max(MAX_BODY_LIMIT))
            .with_state(service)
    }

    pub fn health(&self) -> EdgeHealthResponse {
        let ready = self.is_ready();
        let registered_providers = self
            .registry
            .manifests()
            .into_iter()
            .map(|m| m.id.clone())
            .collect();
        EdgeHealthResponse {
            status: if ready { "ready" } else { "draining" }.to_owned(),
            server_id: self.server_id,
            store_incarnation: self.store_incarnation,
            active_key_version: self.key_ring.active_version(),
            registered_providers,
            ready,
        }
    }

    pub async fn stage_credential(
        &self,
        req: StageCredentialRequest,
    ) -> Result<StageCredentialResponse, EdgeError> {
        let manifest = self.registry.require_enabled(&req.provider_id)?;
        if req.secret_payload.trim().is_empty() {
            return Err(EdgeError::BadRequest("secret_payload must not be empty"));
        }
        let binding = HandleBinding {
            server_id: self.server_id,
            store_incarnation: self.store_incarnation,
            caller_principal: req.caller_principal.clone(),
            provider_id: req.provider_id.clone(),
        };
        let (staged, account_display, install_url) =
            self.prepare_staged_secret(manifest, req).await?;
        let host = staged.host.clone();
        let receipt =
            self.handle_store
                .stage(&self.key_ring, binding, staged, OffsetDateTime::now_utc())?;
        Ok(StageCredentialResponse {
            credential_handle: receipt.handle,
            expires_at: receipt.expires_at,
            host,
            account_display,
            install_url,
        })
    }

    async fn prepare_staged_secret(
        &self,
        manifest: &IntegrationProviderManifest,
        req: StageCredentialRequest,
    ) -> Result<(StagedSecretInput, Option<String>, Option<String>), EdgeError> {
        match req.method_kind {
            StageMethodKind::Token => {
                let host = http_io::resolve_stage_host(manifest, req.host.as_deref())?;
                let input = StagedSecretInput {
                    credential_kind: req.credential_kind,
                    secret: SecretString::new(req.secret_payload),
                    host,
                    account_hint: req.account_hint,
                    expires_at: req.expires_at,
                };
                Ok((input, None, None))
            }
            StageMethodKind::AppFlowCode => {
                let exchanger = self
                    .app_flow_exchangers
                    .get(&req.provider_id)
                    .ok_or(EdgeError::AppFlowUnsupported)?;
                let ctx = AppFlowExchangeContext {
                    manifest,
                    code: req.secret_payload.trim(),
                    configured_host: req.host.as_deref(),
                    correlation_id: &req.correlation_id,
                    egress: &self.egress,
                    rate_limiter: &self.rate_limiter,
                };
                let exchanged = exchanger.exchange(&ctx).await?;
                let host = http_io::resolve_stage_host(manifest, Some(&exchanged.host))?;
                let input = StagedSecretInput {
                    credential_kind: exchanged.credential_kind,
                    secret: exchanged.secret,
                    host,
                    account_hint: exchanged.account_display.clone().or(req.account_hint),
                    expires_at: exchanged.expires_at.or(req.expires_at),
                };
                Ok((input, exchanged.account_display, exchanged.install_url))
            }
        }
    }

    /// Atomically consume a valid single-use handle and return opaque AEAD ciphertext.
    pub fn consume_handle(
        &self,
        req: ConsumeHandleRequest,
    ) -> Result<ConsumeHandleResponse, EdgeError> {
        self.registry.require_enabled(&req.provider_id)?;
        let binding = HandleBinding {
            server_id: self.server_id,
            store_incarnation: self.store_incarnation,
            caller_principal: req.caller_principal,
            provider_id: req.provider_id,
        };
        let input = ConsumeHandleInput {
            binding,
            connection_id: &req.connection_id,
            handle: &req.credential_handle,
        };
        let consumed =
            self.handle_store
                .consume(&self.key_ring, &input, OffsetDateTime::now_utc())?;
        Ok(ConsumeHandleResponse {
            credential_ciphertext_b64: encode_ciphertext_b64(&consumed.encrypted.ciphertext),
            credential_key_version: consumed.encrypted.key_version,
            credential_kind: consumed.credential_kind,
            host: consumed.host,
            account_hint: consumed.account_hint,
            expires_at: consumed.expires_at,
        })
    }

    /// Execute a leased provider operation inside the edge.
    pub async fn execute(&self, req: EdgeExecuteRequest) -> Result<EdgeExecuteResponse, EdgeError> {
        dispatch::execute_operation(self, req).await
    }
}

/// Load TLS server certificate and mode-0600 private key into an `axum_server::tls_rustls::RustlsConfig`.
pub async fn load_tls_config(paths: &TlsPaths) -> Result<RustlsConfig, KeyFileError> {
    let cert_pem = read_public_pem_file(&paths.cert_file)?;
    let key_pem = read_private_file(&paths.key_file, crate::config::MAX_PEM_FILE_BYTES)?;
    RustlsConfig::from_pem(cert_pem, key_pem)
        .await
        .map_err(|_| KeyFileError::InvalidFormat)
}

/// Run the private integration-edge server on a pre-bound TCP listener with optional TLS.
pub async fn serve_edge(
    listener: TcpListener,
    tls: Option<RustlsConfig>,
    service: Arc<EdgeService>,
    handle: Handle<SocketAddr>,
) -> std::io::Result<()> {
    let local_addr = listener.local_addr()?;
    if tls.is_none() && !local_addr.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "non-loopback edge listener requires TLS",
        ));
    }
    let app = EdgeService::router(service).into_make_service();
    match tls {
        Some(cfg) => {
            axum_server::from_tcp_rustls(listener, cfg)?
                .handle(handle)
                .serve(app)
                .await
        }
        None => {
            axum_server::from_tcp(listener)?
                .handle(handle)
                .serve(app)
                .await
        }
    }
}
