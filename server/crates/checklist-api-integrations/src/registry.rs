//! Compiled-in default integration provider registry (`registry_version = 1`, §1.2–§1.3).

use std::sync::Arc;

pub use checklist_integration_edge::catalog::shared_provider_registry;
use checklist_integration_edge::{
    BridgeSecret, EdgeClientConfig, IntegrationEdgeClient, MAX_SECRET_FILE_BYTES,
    read_private_file, read_public_pem_file,
};
use checklist_store_runtime::{Store, identity::IdentityService};

use crate::IntegrationApiService;

/// Build an `IntegrationEdgeClient` from env, falling back to an unroutable loopback client.
pub fn edge_client_from_env() -> IntegrationEdgeClient {
    try_edge_client_from_env().unwrap_or_else(|| {
        let secret = BridgeSecret::from_bytes(vec![0x5a; 32]).expect("32-byte placeholder");
        IntegrationEdgeClient::new(EdgeClientConfig::new("http://127.0.0.1:1", secret))
            .expect("loopback fallback edge client")
    })
}

/// Construct an `IntegrationApiService` using the compiled-in registry and env edge client.
pub fn service_from_runtime(
    store: Arc<Store>,
    identity: Arc<IdentityService>,
) -> IntegrationApiService {
    IntegrationApiService::new(
        store,
        identity,
        Arc::new(edge_client_from_env()),
        shared_provider_registry(),
    )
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
    let secret_raw = read_private_file(
        std::path::Path::new(&env("SECRET_FILE")?),
        MAX_SECRET_FILE_BYTES,
    )
    .ok()?;
    let secret = BridgeSecret::from_bytes(secret_raw.trim_ascii().to_vec()).ok()?;
    let mut cfg = EdgeClientConfig::new(url, secret);
    if let Some(ca_path) = env("CA_FILE") {
        cfg.fleet_ca_pem = read_public_pem_file(std::path::Path::new(&ca_path)).ok();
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
}
