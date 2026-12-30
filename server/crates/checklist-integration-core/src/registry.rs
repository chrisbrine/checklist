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
    pub fn register_source(
        self,
        source: Arc<dyn IssueSource>,
    ) -> Result<Self, RegistryValidationError> {
        let enabled = source.manifest().enabled;
        self.register_source_with_enabled(source, enabled)
    }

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

    pub fn register_manifest(
        mut self,
        manifest: IntegrationProviderManifest,
    ) -> Result<Self, RegistryValidationError> {
        self.insert(manifest, None)?;
        Ok(self)
    }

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
    pub fn builder() -> IntegrationProviderRegistryBuilder {
        IntegrationProviderRegistryBuilder::default()
    }
    pub const fn registry_version(&self) -> u32 {
        self.registry_version
    }
    pub fn manifests(&self) -> Vec<&IntegrationProviderManifest> {
        self.entries.values().map(|e| &e.manifest).collect()
    }
    pub fn manifest(
        &self,
        id: &str,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        self.entries
            .get(id)
            .map(|e| &e.manifest)
            .ok_or(IntegrationRefusalCode::IntegrationProviderUnknown)
    }
    pub fn operational_source(
        &self,
        id: &str,
    ) -> Result<Arc<dyn IssueSource>, IntegrationRefusalCode> {
        let e = self
            .entries
            .get(id)
            .ok_or(IntegrationRefusalCode::IntegrationProviderUnknown)?;
        e.manifest
            .enabled
            .then_some(e.source.as_ref())
            .flatten()
            .map(Arc::clone)
            .ok_or(IntegrationRefusalCode::IntegrationProviderDisabled)
    }
    pub fn require_capability(
        &self,
        id: &str,
        capability: ProviderCapability,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        let m = self.require_enabled(id)?;
        m.capabilities
            .supports(capability)
            .then_some(m)
            .ok_or(IntegrationRefusalCode::IntegrationActionUnsupported)
    }
    pub fn require_action_supported(
        &self,
        id: &str,
        action: ExternalActionKind,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        let m = self.require_enabled(id)?;
        m.capabilities
            .supports_action(action)
            .then_some(m)
            .ok_or(IntegrationRefusalCode::IntegrationActionUnsupported)
    }
    pub fn require_enabled(
        &self,
        id: &str,
    ) -> Result<&IntegrationProviderManifest, IntegrationRefusalCode> {
        let m = self.manifest(id)?;
        m.enabled
            .then_some(m)
            .ok_or(IntegrationRefusalCode::IntegrationProviderDisabled)
    }
}
