//! Private HTTP/TLS server and core service coordinator for `checklist-integration-edge`.
mod app_flow;
mod attachment;
mod dispatch;
mod handlers;
#[cfg(test)]
mod hardening_tests;
mod http_io;
#[cfg(test)]
mod metrics_tests;
mod oauth;
mod staging;
#[cfg(test)]
mod tests;
mod webhook;

use crate::{
    auth::BridgeSecret,
    config::{TlsPaths, read_private_file, read_public_pem_file},
    credentials::{ConsumeHandleInput, CredentialHandleStore, HandleBinding, IntegrationKeyRing},
    egress::EgressHttpClient,
    error::{EdgeError, KeyFileError},
    protocol::{
        ConsumeHandleRequest, ConsumeHandleResponse, EdgeExecuteRequest, EdgeExecuteResponse,
        EdgeHealthResponse, ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_HEALTH, ROUTE_HEALTH_LIVE,
        ROUTE_HEALTH_READY, ROUTE_METRICS, ROUTE_REFRESH_OAUTH, ROUTE_STAGE_CREDENTIAL,
        ROUTE_WEBHOOK_SECRET_PROVISION, ROUTE_WEBHOOK_VERIFY, encode_ciphertext_b64,
    },
    rate_limit::RateLimitScheduler,
    vault::VaultSecretResolver,
};
pub use app_flow::{
    AppFlowExchangeContext, AppFlowExchangeResult, AppFlowExchanger, AppFlowFuture,
    JsonAppFlowExchanger,
};
use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};
use axum_server::{Handle, tls_rustls::RustlsConfig};
use checklist_integration_core::IntegrationProviderRegistry;
use reqwest::Client;
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use time::OffsetDateTime;
use tokio::sync::Semaphore;
use uuid::Uuid;

const MAX_BODY_LIMIT: usize = 2 * 1024 * 1024;
const ATTACHMENT_BUFFER_BUDGET_MIB: usize = 64;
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
    pub(crate) attachment_buffer_budget: Arc<Semaphore>,
    oauth: oauth::DeviceFlows,
    ready: AtomicBool,
}
impl EdgeService {
    pub fn new(p: EdgeServiceParts) -> Result<Self, EdgeError> {
        let internal_upload_client =
            http_io::build_internal_upload_client(p.internal_ca_pem.as_deref())?;
        Ok(Self {
            server_id: p.server_id,
            store_incarnation: p.store_incarnation,
            key_ring: p.key_ring,
            bridge_secret: p.bridge_secret,
            handle_store: CredentialHandleStore::new(),
            registry: p.registry,
            egress: p.egress,
            rate_limiter: p.rate_limiter,
            vault: p.vault,
            app_flow_exchangers: p.app_flow_exchangers,
            internal_upload_client,
            attachment_buffer_budget: Arc::new(Semaphore::new(ATTACHMENT_BUFFER_BUDGET_MIB)),
            oauth: oauth::DeviceFlows::from_env(),
            ready: AtomicBool::new(true),
        })
    }
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
    pub fn start_draining(&self) {
        self.ready.store(false, Ordering::Release);
    }
    pub fn router(service: Arc<Self>) -> Router {
        use handlers as h;
        Router::new()
            .route(ROUTE_HEALTH_LIVE, get(h::handle_health_live))
            .route(ROUTE_HEALTH_READY, get(h::handle_health_ready))
            .route(ROUTE_HEALTH, get(h::handle_internal_health))
            .route(ROUTE_METRICS, get(h::handle_internal_metrics))
            .route(ROUTE_STAGE_CREDENTIAL, post(h::handle_stage_credential))
            .route(ROUTE_CONSUME_HANDLE, post(h::handle_consume_handle))
            .route(ROUTE_EXECUTE, post(h::handle_execute))
            .route(ROUTE_REFRESH_OAUTH, post(h::handle_refresh_oauth))
            .route(
                ROUTE_WEBHOOK_SECRET_PROVISION,
                post(h::handle_webhook_secret_provision),
            )
            .route(ROUTE_WEBHOOK_VERIFY, post(h::handle_webhook_verify))
            .fallback(h::handle_not_found)
            .layer(DefaultBodyLimit::max(MAX_BODY_LIMIT))
            .with_state(service)
    }
    pub fn operator_router(service: Arc<Self>) -> Router {
        Router::new()
            .route("/metrics", get(handlers::handle_operator_metrics))
            .with_state(service)
    }
    pub fn metrics(&self) -> Arc<crate::metrics::EdgeMetrics> {
        self.egress.metrics()
    }
    pub fn health(&self) -> EdgeHealthResponse {
        let ready = self.is_ready();
        let providers = self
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
            registered_providers: providers,
            ready,
        }
    }
    pub fn consume_handle(
        &self,
        req: ConsumeHandleRequest,
    ) -> Result<ConsumeHandleResponse, EdgeError> {
        self.registry.require_enabled(&req.provider_id)?;
        let input = ConsumeHandleInput {
            binding: self.binding(req.caller_principal, req.provider_id),
            connection_id: &req.connection_id,
            handle: &req.credential_handle,
        };
        let c = self
            .handle_store
            .consume(&self.key_ring, &input, OffsetDateTime::now_utc())?;
        Ok(ConsumeHandleResponse {
            credential_ciphertext_b64: encode_ciphertext_b64(&c.encrypted.ciphertext),
            credential_key_version: c.encrypted.key_version,
            credential_kind: c.credential_kind,
            host: c.host,
            account_hint: c.account_hint,
            expires_at: c.expires_at,
            oauth_client_id: c.oauth_client_id,
        })
    }
    pub async fn execute(&self, req: EdgeExecuteRequest) -> Result<EdgeExecuteResponse, EdgeError> {
        dispatch::execute_operation(self, req).await
    }
    fn binding(&self, caller_principal: String, provider_id: String) -> HandleBinding {
        HandleBinding {
            server_id: self.server_id,
            store_incarnation: self.store_incarnation,
            caller_principal,
            provider_id,
        }
    }
}
pub async fn load_tls_config(paths: &TlsPaths) -> Result<RustlsConfig, KeyFileError> {
    let cert_pem = read_public_pem_file(&paths.cert_file)?;
    let key_pem = read_private_file(&paths.key_file, crate::config::MAX_PEM_FILE_BYTES)?;
    RustlsConfig::from_pem(cert_pem, key_pem)
        .await
        .map_err(|_| KeyFileError::InvalidFormat)
}
pub async fn serve_edge(
    listener: TcpListener,
    tls: Option<RustlsConfig>,
    service: Arc<EdgeService>,
    handle: Handle<SocketAddr>,
) -> std::io::Result<()> {
    if tls.is_none() && !listener.local_addr()?.ip().is_loopback() {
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
