//! Compiled provider plug-ins. Only the edge executable builds operational sources.

use std::sync::{Arc, OnceLock};

use checklist_integration_core::{
    IntegrationProviderManifest, IntegrationProviderRegistry, IssueSource, RegistryValidationError,
};
use checklist_integration_gitea::{GITEA_PROVIDER_ID, GiteaIssueSource, gitea_manifest};
use checklist_integration_github::{GitHubIssueSource, github_manifest};
use checklist_integration_sentry::{SentryIssueSource, sentry_manifest};

use crate::EgressHttpClient;

#[derive(Clone, Copy)]
struct ProviderPlugin {
    manifest: fn() -> IntegrationProviderManifest,
    source: fn(reqwest::Client) -> Arc<dyn IssueSource>,
}

const PROVIDERS: &[ProviderPlugin] = &[
    ProviderPlugin {
        manifest: github_manifest,
        source: |client| Arc::new(GitHubIssueSource::with_client(Default::default(), client)),
    },
    ProviderPlugin {
        manifest: sentry_manifest,
        source: |client| Arc::new(SentryIssueSource::with_client(Default::default(), client)),
    },
    ProviderPlugin {
        manifest: gitea_manifest,
        source: |client| Arc::new(GiteaIssueSource::with_client(Default::default(), client)),
    },
];

/// API and transactional write-back share metadata without constructing clients or adapters.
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

/// Attach edge-only adapters. A configured Gitea pin never falls back to public DNS.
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
        let client = match (manifest.id.as_str(), egress.pinned_gitea()) {
            (GITEA_PROVIDER_ID, Some(pin)) => {
                EgressHttpClient::build_pinned_gitea_client(pin, gitea_ca)
                    .map_err(|err| err.to_string())?
            }
            _ => egress.public_adapter_client(),
        };
        let source = (plugin.source)(client);
        if source.manifest() != &manifest {
            return Err(format!("adapter manifest mismatch for {}", manifest.id));
        }
        builder = builder
            .register_source(source)
            .map_err(|err| err.to_string())?;
    }
    Ok(builder.build())
}

#[cfg(test)]
mod tests;
