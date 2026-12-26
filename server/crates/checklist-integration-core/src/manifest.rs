//! Versioned provider manifest contracts (`docs/external-integrations.md` §1.2).

mod host_rules;
mod setup_rules;
mod validate;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::RegistryValidationError;
use crate::model::{ExternalActionKind, NormalizedExternalState};

/// Supported integration provider registry contract major version (§1.2).
pub const REGISTRY_VERSION: u32 = 1;

/// Generic client category glyph selector (§1.2, §7.6). Unknown values fall back to `Other`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    CodeHost,
    ErrorMonitor,
    IssueTracker,
    #[serde(other)]
    Other,
}

/// Singular and plural display nouns rendered by clients (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DisplayNoun {
    pub singular: String,
    pub plural: String,
}

/// Whether the provider host is fixed or operator-supplied (§1.2).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostMode {
    Fixed,
    Configurable,
}

/// Provider host configuration (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderHostConfig {
    pub mode: HostMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_host: Option<String>,
}

/// Pinned upstream API version sent on every request (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ApiVersionPin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    pub version_value: String,
}

/// Supported credential mechanisms (§1.2).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    GithubAppInstallation,
    FineGrainedPat,
    InternalIntegrationToken,
    BotToken,
    VaultReference,
}

/// Named capability selector for gating operations against a manifest.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCapability {
    Intake,
    FullFetch,
    Attachments,
    Comment,
    Close,
    CloseNotPlanned,
    Reopen,
    Resolve,
    ResolveInCommit,
    ResolveInNextRelease,
    Unresolve,
    Counts,
    Visibility,
    WebhookNudge,
    ConditionalEtag,
    CrossSourceRefs,
}

/// Declared boolean capabilities of a provider (§1.2).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub intake: bool,
    pub full_fetch: bool,
    pub attachments: bool,
    pub comment: bool,
    pub close: bool,
    pub close_not_planned: bool,
    pub reopen: bool,
    pub resolve: bool,
    pub resolve_in_commit: bool,
    pub resolve_in_next_release: bool,
    pub unresolve: bool,
    pub counts: bool,
    pub visibility: bool,
    pub webhook_nudge: bool,
    pub conditional_etag: bool,
    pub cross_source_refs: bool,
}

impl ProviderCapabilities {
    /// True when the named capability is enabled in this manifest.
    pub const fn supports(self, capability: ProviderCapability) -> bool {
        if let Some(supported) = self.supports_core(capability) {
            return supported;
        }
        self.supports_extended(capability)
    }

    const fn supports_core(self, capability: ProviderCapability) -> Option<bool> {
        Some(match capability {
            ProviderCapability::Intake => self.intake,
            ProviderCapability::FullFetch => self.full_fetch,
            ProviderCapability::Attachments => self.attachments,
            ProviderCapability::Comment => self.comment,
            ProviderCapability::Close => self.close,
            ProviderCapability::CloseNotPlanned => self.close_not_planned,
            ProviderCapability::Reopen => self.reopen,
            ProviderCapability::Resolve => self.resolve,
            _ => return None,
        })
    }

    const fn supports_extended(self, capability: ProviderCapability) -> bool {
        match capability {
            ProviderCapability::ResolveInCommit => self.resolve_in_commit,
            ProviderCapability::ResolveInNextRelease => self.resolve_in_next_release,
            ProviderCapability::Unresolve => self.unresolve,
            ProviderCapability::Counts => self.counts,
            ProviderCapability::Visibility => self.visibility,
            ProviderCapability::WebhookNudge => self.webhook_nudge,
            ProviderCapability::ConditionalEtag => self.conditional_etag,
            ProviderCapability::CrossSourceRefs => self.cross_source_refs,
            _ => false,
        }
    }

    /// True when this provider supports the given outbound action kind.
    pub const fn supports_action(self, action: ExternalActionKind) -> bool {
        match action {
            ExternalActionKind::Comment => self.comment,
            ExternalActionKind::CloseCompleted => self.close,
            ExternalActionKind::CloseNotPlanned => self.close_not_planned,
            ExternalActionKind::Reopen => self.reopen,
            ExternalActionKind::Resolve => self.resolve,
            ExternalActionKind::Unresolve => self.unresolve,
        }
    }
}

/// Guided setup mechanism (§1.2).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupMethodKind {
    AppFlow,
    Token,
    VaultReference,
}

/// Pre-step setup input kind (§1.2).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupInputKind {
    Text,
    Host,
}

/// Pre-step input field shown before setup URLs that interpolate it (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetupInputField {
    pub id: String,
    pub label: String,
    pub kind: SetupInputKind,
    pub required: bool,
    pub placeholder: String,
    pub help: String,
}

/// `https://` settings URL template validated against provider host allowlists (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SettingsPageTemplate {
    pub label: String,
    pub url_template: String,
}

/// Read-only permission requirement shown during setup (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderPermission {
    pub name: String,
    pub level: String,
    pub reason: String,
    pub required: bool,
}

/// Guided setup method descriptor (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetupMethodDescriptor {
    pub kind: SetupMethodKind,
    pub label: String,
    pub attribution: String,
    #[serde(default)]
    pub inputs: Vec<SetupInputField>,
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_page: Option<SettingsPageTemplate>,
    #[serde(default)]
    pub permissions: Vec<ProviderPermission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_note: Option<String>,
}

/// Write-back action option descriptor for link configuration UI (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderActionDescriptor {
    pub id: String,
    pub label: String,
    pub help: String,
    pub default_enabled: bool,
}

/// Edge concurrency ceiling and rate-limit backoff hints (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RateLimitHints {
    pub max_concurrent_requests: u32,
    pub default_page_size: u32,
    pub supports_etag: bool,
    pub respects_retry_after: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_header: Option<String>,
}

/// Complete server-owned metadata manifest for one integration provider (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IntegrationProviderManifest {
    pub id: String,
    pub registry_version: u32,
    pub adapter_version: String,
    pub enabled: bool,
    pub display_name: String,
    pub summary: String,
    pub category: ProviderCategory,
    pub item_noun: DisplayNoun,
    pub scope_noun: DisplayNoun,
    pub scope_placeholder: String,
    pub default_triage_name: String,
    pub host: ProviderHostConfig,
    pub host_allowlist_templates: Vec<String>,
    pub api_version_pin: ApiVersionPin,
    pub credential_kinds: Vec<CredentialKind>,
    pub capabilities: ProviderCapabilities,
    pub setup_methods: Vec<SetupMethodDescriptor>,
    pub actions: Vec<ProviderActionDescriptor>,
    pub state_labels: BTreeMap<NormalizedExternalState, String>,
    pub rate_limit_hints: RateLimitHints,
}

impl IntegrationProviderManifest {
    /// Validate every §1.2 constraint before admitting this manifest into a registry.
    pub fn validate(&self) -> Result<(), RegistryValidationError> {
        validate::validate_manifest(self)
    }

    /// True when `candidate_host` satisfies this manifest's `host_allowlist_templates`.
    pub fn host_allowed(&self, candidate_host: &str, configured_host: Option<&str>) -> bool {
        validate::host_matches_allowlist(
            candidate_host,
            &self.host_allowlist_templates,
            self.host.mode,
            configured_host,
        )
    }

    /// True when `url` is a valid `https://` URL whose host is allowlisted for this provider.
    pub fn url_allowed(&self, url: &str, configured_host: Option<&str>) -> bool {
        validate::url_matches_allowlist(
            url,
            &self.host_allowlist_templates,
            self.host.mode,
            configured_host,
        )
    }

    /// Display label for `state`, falling back to a plain-English label if absent.
    pub fn state_label(&self, state: NormalizedExternalState) -> &str {
        self.state_labels
            .get(&state)
            .map(String::as_str)
            .unwrap_or_else(|| state.default_label())
    }
}
