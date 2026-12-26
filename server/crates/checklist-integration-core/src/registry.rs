//! Immutable, validated, versioned integration provider registry (§1.2).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::{IntegrationRefusalCode, RegistryValidationError};
use crate::manifest::{IntegrationProviderManifest, ProviderCapability, REGISTRY_VERSION};
use crate::model::ExternalActionKind;
use crate::source::IssueSource;

struct RegisteredProvider {
    manifest: IntegrationProviderManifest,
    source: Option<Arc<dyn IssueSource>>,
}

/// Atomic builder that validates every provider before publishing a registry.
#[derive(Default)]
pub struct IntegrationProviderRegistryBuilder {
    entries: BTreeMap<String, RegisteredProvider>,
}

impl IntegrationProviderRegistryBuilder {
    /// Register an `IssueSource` adapter using its manifest's `enabled` flag.
    pub fn register_source(
        self,
        source: Arc<dyn IssueSource>,
    ) -> Result<Self, RegistryValidationError> {
        let enabled = source.manifest().enabled;
        self.register_source_with_enabled(source, enabled)
    }

    /// Register an `IssueSource` adapter with an explicit host-owned `enabled` override.
    pub fn register_source_with_enabled(
        mut self,
        source: Arc<dyn IssueSource>,
        enabled: bool,
    ) -> Result<Self, RegistryValidationError> {
        let mut manifest = source.manifest().clone();
        manifest.enabled = enabled;
        self.insert(manifest, Some(source))?;
        Ok(self)
    }

    /// Register metadata-only provider manifest (used by components without network adapters).
    pub fn register_manifest(
        mut self,
        manifest: IntegrationProviderManifest,
    ) -> Result<Self, RegistryValidationError> {
        self.insert(manifest, None)?;
        Ok(self)
    }

    /// Finalize the validated, immutable registry.
    pub fn build(self) -> IntegrationProviderRegistry {
        IntegrationProviderRegistry {
            registry_version: REGISTRY_VERSION,
            entries: self.entries,
        }
    }

    fn insert(
        &mut self,
        manifest: IntegrationProviderManifest,
        source: Option<Arc<dyn IssueSource>>,
    ) -> Result<(), RegistryValidationError> {
        manifest.validate()?;
        if self.entries.contains_key(&manifest.id) {
            return Err(RegistryValidationError::DuplicateProviderId(manifest.id));
        }
        let id = manifest.id.clone();
        self.entries
            .insert(id, RegisteredProvider { manifest, source });
        Ok(())
    }
}

/// Compiled-in, immutable registry of validated external issue integration providers (§1.2).
pub struct IntegrationProviderRegistry {
    registry_version: u32,
    entries: BTreeMap<String, RegisteredProvider>,
}

impl IntegrationProviderRegistry {
    /// Create a fresh atomic registry builder.
    pub fn builder() -> IntegrationProviderRegistryBuilder {
        IntegrationProviderRegistryBuilder::default()
    }

    /// Contract major version enforced by this registry (`1`).
    pub const fn registry_version(&self) -> u32 {
        self.registry_version
    }

    /// Return all registered provider manifests in deterministic `id` order (including disabled).
    pub fn manifests(&self) -> Vec<&IntegrationProviderManifest> {
        self.entries.values().map(|entry| &entry.manifest).collect()
    }

    /// Read manifest metadata for any known provider (enabled or disabled).
    /// Unknown providers refuse with `INTEGRATION_PROVIDER_UNKNOWN`.
    pub fn manifest(
        &self,
        provider_id: &str,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        self.entries
            .get(provider_id)
            .map(|entry| &entry.manifest)
            .ok_or(IntegrationRefusalCode::IntegrationProviderUnknown)
    }

    /// Resolve an operational adapter for dispatch.
    /// Unknown providers refuse with `INTEGRATION_PROVIDER_UNKNOWN`;
    /// disabled providers refuse with `INTEGRATION_PROVIDER_DISABLED`.
    pub fn operational_source(
        &self,
        provider_id: &str,
    ) -> Result<Arc<dyn IssueSource>, IntegrationRefusalCode> {
        let entry = self
            .entries
            .get(provider_id)
            .ok_or(IntegrationRefusalCode::IntegrationProviderUnknown)?;
        if !entry.manifest.enabled {
            return Err(IntegrationRefusalCode::IntegrationProviderDisabled);
        }
        entry
            .source
            .as_ref()
            .map(Arc::clone)
            .ok_or(IntegrationRefusalCode::IntegrationProviderDisabled)
    }

    /// Verify provider is known, enabled, and declares `capability`.
    pub fn require_capability(
        &self,
        provider_id: &str,
        capability: ProviderCapability,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        let manifest = self.require_enabled(provider_id)?;
        manifest
            .capabilities
            .supports(capability)
            .then_some(manifest)
            .ok_or(IntegrationRefusalCode::IntegrationActionUnsupported)
    }

    /// Verify provider is known, enabled, and supports outbound `action`.
    pub fn require_action_supported(
        &self,
        provider_id: &str,
        action: ExternalActionKind,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        let manifest = self.require_enabled(provider_id)?;
        manifest
            .capabilities
            .supports_action(action)
            .then_some(manifest)
            .ok_or(IntegrationRefusalCode::IntegrationActionUnsupported)
    }

    /// Verify provider exists and is enabled (returns `INTEGRATION_PROVIDER_UNKNOWN` or `INTEGRATION_PROVIDER_DISABLED`).
    pub fn require_enabled(
        &self,
        provider_id: &str,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        let manifest = self.manifest(provider_id)?;
        manifest
            .enabled
            .then_some(manifest)
            .ok_or(IntegrationRefusalCode::IntegrationProviderDisabled)
    }
}
