//! Compiled-in default integration provider registry (`registry_version = 1`, §1.2–§1.3).
use std::sync::{Arc, OnceLock};

use checklist_integration_edge::auth::zeroize_bytes;
pub use checklist_integration_edge::catalog::shared_provider_registry;
use checklist_integration_edge::{
    BridgeSecret, EdgeClientConfig, IntegrationEdgeClient, MAX_SECRET_FILE_BYTES,
    integration_store_rotation, read_private_file, read_public_pem_file,
};
use checklist_store_integrations::IntegrationStore;
use checklist_store_runtime::{Store, identity::IdentityService};

use crate::IntegrationApiService;

pub fn shared_edge_client() -> Arc<IntegrationEdgeClient> {
    static CLIENT: OnceLock<Arc<IntegrationEdgeClient>> = OnceLock::new();
    Arc::clone(CLIENT.get_or_init(|| Arc::new(build_edge_client_from_env())))
}
pub fn edge_client_for_store(store: &Store) -> IntegrationEdgeClient {
    let rotation = integration_store_rotation!(IntegrationStore, store.integrations().clone());
    shared_edge_client()
        .as_ref()
        .clone()
        .with_rotation_store(rotation)
}
pub fn service_from_runtime(store: Arc<Store>, id: Arc<IdentityService>) -> IntegrationApiService {
    let edge = Arc::new(edge_client_for_store(&store));
    IntegrationApiService::new(store, id, edge, shared_provider_registry())
}
fn build_edge_client_from_env() -> IntegrationEdgeClient {
    try_edge_client_from_env().unwrap_or_else(|| {
        let secret = BridgeSecret::from_bytes(vec![0x5a; 32]).expect("32-byte placeholder");
        IntegrationEdgeClient::new(EdgeClientConfig::new("http://127.0.0.1:1", secret))
            .expect("loopback fallback edge client")
    })
}
fn try_edge_client_from_env() -> Option<IntegrationEdgeClient> {
    let env = |k| {
        let alt = format!("CHECKLIST_SERVER_INTEGRATION_EDGE_{k}");
        std::env::var(format!("CHECKLIST_INTEGRATION_EDGE_{k}"))
            .ok()
            .or_else(|| std::env::var(alt).ok())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let url = env("URL")?;
    let path = env("SECRET_FILE")?;
    let mut raw = read_private_file(std::path::Path::new(&path), MAX_SECRET_FILE_BYTES).ok()?;
    let secret = BridgeSecret::from_bytes(raw.trim_ascii().to_vec());
    zeroize_bytes(&mut raw);
    let mut cfg = EdgeClientConfig::new(url, secret.ok()?);
    if let Some(ca) = env("CA_FILE") {
        cfg.fleet_ca_pem = read_public_pem_file(std::path::Path::new(&ca)).ok();
    }
    IntegrationEdgeClient::new(cfg).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_integration_core::{IntegrationRefusalCode, REGISTRY_VERSION};

    #[test]
    fn api_uses_shared_metadata_without_adapters() {
        let reg = shared_provider_registry();
        assert_eq!(reg.registry_version(), REGISTRY_VERSION);
        assert!(Arc::ptr_eq(
            &reg,
            &checklist_integration_edge::catalog::shared_provider_registry()
        ));
        for manifest in reg.manifests() {
            assert!(reg.operational_source(&manifest.id).is_err());
        }
        assert_eq!(
            reg.manifest("unknown_provider").unwrap_err(),
            IntegrationRefusalCode::IntegrationProviderUnknown
        );
    }

    #[test]
    fn shared_edge_client_is_cached_across_calls() {
        let first = shared_edge_client();
        let second = shared_edge_client();
        assert!(Arc::ptr_eq(&first, &second));
    }
}
