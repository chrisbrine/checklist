//! Versioned provider manifest contracts (`docs/external-integrations.md` §1.2).
mod host_rules;
mod setup_rules;
pub(crate) mod validate;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::RegistryValidationError;
use crate::model::{ExternalActionKind, NormalizedExternalState};

pub const REGISTRY_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    CodeHost,
    ErrorMonitor,
    IssueTracker,
    #[serde(other)]
    Other,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DisplayNoun {
    pub singular: String,
    pub plural: String,
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostMode {
    Fixed,
    Configurable,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderHostConfig {
    pub mode: HostMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_host: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ApiVersionPin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    pub version_value: String,
}
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    GithubAppInstallation,
    FineGrainedPat,
    OauthToken,
    InternalIntegrationToken,
    BotToken,
    VaultReference,
}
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
    pub const fn supports(self, capability: ProviderCapability) -> bool {
        use ProviderCapability as C;
        match capability {
            C::Intake => self.intake,
            C::FullFetch => self.full_fetch,
            C::Attachments => self.attachments,
            C::Comment => self.comment,
            C::Close => self.close,
            C::CloseNotPlanned => self.close_not_planned,
            C::Reopen => self.reopen,
            C::Resolve => self.resolve,
            other => self.supports_ext(other),
        }
    }
    const fn supports_ext(self, capability: ProviderCapability) -> bool {
        use ProviderCapability as C;
        match capability {
            C::ResolveInCommit => self.resolve_in_commit,
            C::ResolveInNextRelease => self.resolve_in_next_release,
            C::Unresolve => self.unresolve,
            C::Counts => self.counts,
            C::Visibility => self.visibility,
            C::WebhookNudge => self.webhook_nudge,
            C::ConditionalEtag => self.conditional_etag,
            C::CrossSourceRefs => self.cross_source_refs,
            _ => false,
        }
    }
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
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupMethodKind {
    AppFlow,
    Token,
    VaultReference,
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupInputKind {
    Text,
    Host,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetupInputField {
    pub id: String,
    pub label: String,
    pub kind: SetupInputKind,
    pub required: bool,
    pub placeholder: String,
    pub help: String,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SettingsPageTemplate {
    pub label: String,
    pub url_template: String,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderPermission {
    pub name: String,
    pub level: String,
    pub reason: String,
    pub required: bool,
}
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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderActionDescriptor {
    pub id: String,
    pub label: String,
    pub help: String,
    pub default_enabled: bool,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RateLimitHints {
    pub max_concurrent_requests: u32,
    pub default_page_size: u32,
    pub supports_etag: bool,
    pub respects_retry_after: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_header: Option<String>,
}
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
    pub fn validate(&self) -> Result<(), RegistryValidationError> {
        validate::validate_manifest(self)
    }
    pub fn host_allowed(&self, candidate_host: &str, configured_host: Option<&str>) -> bool {
        let (tpls, mode) = (&self.host_allowlist_templates, self.host.mode);
        validate::host_matches_allowlist(candidate_host, tpls, mode, configured_host)
    }
    pub fn url_allowed(&self, url: &str, configured_host: Option<&str>) -> bool {
        let (tpls, mode) = (&self.host_allowlist_templates, self.host.mode);
        validate::url_matches_allowlist(url, tpls, mode, configured_host)
    }
    pub fn state_label(&self, state: NormalizedExternalState) -> &str {
        self.state_labels
            .get(&state)
            .map(String::as_str)
            .unwrap_or_else(|| state.default_label())
    }
}
