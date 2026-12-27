//! Compiled-in default integration provider registry (`registry_version = 1`, §1.2–§1.3).

use std::sync::{Arc, OnceLock};

use checklist_integration_core::{IntegrationProviderRegistry, RegistryValidationError};
use checklist_integration_edge::{
    BridgeSecret, EdgeClientConfig, IntegrationEdgeClient, MAX_SECRET_FILE_BYTES,
    read_private_file, read_public_pem_file,
};
use checklist_integration_gitea::gitea_manifest;
use checklist_integration_github::github_manifest;
use checklist_integration_sentry::sentry_manifest;
use checklist_store_runtime::{Store, identity::IdentityService};

use crate::IntegrationApiService;

/// Build the compiled-in default registry with `github`, `sentry`, and `gitea`.
fn default_provider_registry() -> Result<IntegrationProviderRegistry, RegistryValidationError> {
    build_provider_registry(&[])
}

/// Shared immutable compiled-in provider registry cached once per process.
pub fn shared_provider_registry() -> Arc<IntegrationProviderRegistry> {
    static REG: OnceLock<Arc<IntegrationProviderRegistry>> = OnceLock::new();
    Arc::clone(REG.get_or_init(|| {
        Arc::new(default_provider_registry().expect("compiled-in provider registry must validate"))
    }))
}

/// Build an `IntegrationEdgeClient` from env, falling back to an unroutable loopback client.
pub fn edge_client_from_env() -> IntegrationEdgeClient {
    try_edge_client_from_env().unwrap_or_else(disabled_edge_client)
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

fn disabled_edge_client() -> IntegrationEdgeClient {
    let secret = BridgeSecret::from_bytes(vec![0x5a; 32]).expect("32-byte placeholder");
    IntegrationEdgeClient::new(EdgeClientConfig::new("http://127.0.0.1:1", secret))
        .expect("loopback fallback edge client")
}

fn build_provider_registry(
    disabled_ids: &[&str],
) -> Result<IntegrationProviderRegistry, RegistryValidationError> {
    let mut b = IntegrationProviderRegistry::builder();
    for mut m in [github_manifest(), sentry_manifest(), gitea_manifest()] {
        m.enabled &= !disabled_ids.contains(&m.id.as_str());
        b = b.register_manifest(m)?;
    }
    Ok(b.build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_integration_core::{IntegrationRefusalCode, REGISTRY_VERSION};

    #[test]
    fn default_registry_validates_all_three_providers_at_v1() {
        let reg = default_provider_registry().expect("default registry");
        assert_eq!(reg.registry_version(), REGISTRY_VERSION);
        let ids: Vec<&str> = reg.manifests().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gitea", "github", "sentry"]);
        for id in ids {
            assert!(reg.require_enabled(id).is_ok());
        }
        assert_eq!(
            reg.manifest("linear").unwrap_err(),
            IntegrationRefusalCode::IntegrationProviderUnknown
        );
    }

    #[test]
    fn disabled_override_keeps_manifest_readable_and_refuses_writes() {
        let reg = build_provider_registry(&["sentry"]).expect("registry");
        assert!(!reg.manifest("sentry").unwrap().enabled);
        assert_eq!(
            reg.require_enabled("sentry").unwrap_err(),
            IntegrationRefusalCode::IntegrationProviderDisabled
        );
        assert!(reg.require_enabled("github").is_ok());
    }
}
