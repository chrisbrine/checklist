//! Compiled provider plug-ins. Only the edge executable builds operational sources.
use std::sync::{Arc, OnceLock};

use checklist_integration_core::{
    IntegrationProviderManifest, IntegrationProviderRegistry, IssueSource, OutboundHttp,
    RegistryValidationError,
};
use checklist_integration_gitea::{GITEA_PROVIDER_ID, GiteaIssueSource, gitea_manifest};
use checklist_integration_github::{GitHubIssueSource, github_manifest};
use checklist_integration_sentry::{SentryIssueSource, sentry_manifest};

use crate::{EgressHttpClient, egress::EdgeEgressExecutor};

#[derive(Clone, Copy)]
struct ProviderPlugin {
    manifest: fn() -> IntegrationProviderManifest,
    source: fn(Arc<dyn OutboundHttp>) -> Arc<dyn IssueSource>,
}
const PROVIDERS: &[ProviderPlugin] = &[
    ProviderPlugin {
        manifest: github_manifest,
        source: |http| Arc::new(GitHubIssueSource::with_outbound(Default::default(), http)),
    },
    ProviderPlugin {
        manifest: sentry_manifest,
        source: |http| Arc::new(SentryIssueSource::with_outbound(Default::default(), http)),
    },
    ProviderPlugin {
        manifest: gitea_manifest,
        source: |http| Arc::new(GiteaIssueSource::with_outbound(Default::default(), http)),
    },
];
pub fn shared_provider_registry() -> Arc<IntegrationProviderRegistry> {
    static REGISTRY: OnceLock<Arc<IntegrationProviderRegistry>> = OnceLock::new();
    Arc::clone(REGISTRY.get_or_init(|| {
        Arc::new(metadata_registry(PROVIDERS).expect("compiled provider manifests must validate"))
    }))
}
fn metadata_registry(
    plugins: &[ProviderPlugin],
) -> Result<IntegrationProviderRegistry, RegistryValidationError> {
    let mut builder = IntegrationProviderRegistry::builder();
    for plugin in plugins {
        builder = builder.register_manifest((plugin.manifest)())?;
    }
    Ok(builder.build())
}
pub fn edge_provider_registry(
    egress: &EgressHttpClient,
    gitea_ca: Option<&[u8]>,
) -> Result<IntegrationProviderRegistry, String> {
    source_registry(PROVIDERS, egress, gitea_ca)
}
fn source_registry(
    plugins: &[ProviderPlugin],
    egress: &EgressHttpClient,
    gitea_ca: Option<&[u8]>,
) -> Result<IntegrationProviderRegistry, String> {
    let mut builder = IntegrationProviderRegistry::builder();
    for plugin in plugins {
        let manifest = (plugin.manifest)();
        let pe = match (manifest.id.as_str(), egress.pinned_gitea()) {
            (GITEA_PROVIDER_ID, Some(pin)) => {
                EgressHttpClient::for_pinned_gitea_adapter(pin, gitea_ca)
                    .map_err(|e| e.to_string())?
            }
            _ => egress.clone(),
        };
        let outbound: Arc<dyn OutboundHttp> =
            Arc::new(EdgeEgressExecutor::new(pe, manifest.clone()));
        let source = (plugin.source)(outbound);
        if source.manifest() != &manifest {
            return Err(format!("adapter manifest mismatch for {}", manifest.id));
        }
        builder = builder.register_source(source).map_err(|e| e.to_string())?;
    }
    Ok(builder.build())
}
#[cfg(test)]
mod tests;
