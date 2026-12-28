//! Validated Sentry (`sentry.io`) provider manifest (`docs/external-integrations.md` §1.2–1.3).

use std::collections::BTreeMap;

use checklist_integration_core as core;
use core::{IntegrationProviderManifest, NormalizedExternalState, ProviderCapabilities};
use core::{ProviderActionDescriptor, ProviderPermission, SetupMethodDescriptor};

pub(crate) const SENTRY_PROVIDER_ID: &str = "sentry";
pub(crate) const SENTRY_DEFAULT_HOST: &str = "sentry.io";
pub(crate) const SENTRY_ADAPTER_VERSION: &str = "0.1.0";

/// Build the immutable, server-owned provider manifest for Sentry (`sentry.io`).
pub fn sentry_manifest() -> IntegrationProviderManifest {
    IntegrationProviderManifest {
        id: SENTRY_PROVIDER_ID.to_owned(),
        registry_version: core::REGISTRY_VERSION,
        adapter_version: SENTRY_ADAPTER_VERSION.to_owned(),
        enabled: true,
        display_name: "Sentry".to_owned(),
        summary: "Errors and crashes from Sentry projects".to_owned(),
        category: core::ProviderCategory::ErrorMonitor,
        item_noun: core::DisplayNoun {
            singular: "error".to_owned(),
            plural: "errors".to_owned(),
        },
        scope_noun: core::DisplayNoun {
            singular: "project".to_owned(),
            plural: "projects".to_owned(),
        },
        scope_placeholder: "org/project".to_owned(),
        default_triage_name: "Sentry errors".to_owned(),
        host: core::ProviderHostConfig {
            mode: core::HostMode::Fixed,
            default_host: Some(SENTRY_DEFAULT_HOST.to_owned()),
        },
        host_allowlist_templates: vec![SENTRY_DEFAULT_HOST.to_owned(), "*.sentry.io".to_owned()],
        api_version_pin: core::ApiVersionPin {
            header_name: None,
            version_value: "v0".to_owned(),
        },
        credential_kinds: vec![
            core::CredentialKind::InternalIntegrationToken,
            core::CredentialKind::OauthToken,
            core::CredentialKind::VaultReference,
        ],
        capabilities: sentry_capabilities(),
        setup_methods: sentry_setup_methods(),
        actions: sentry_actions(),
        state_labels: sentry_state_labels(),
        rate_limit_hints: core::RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 25,
            supports_etag: false,
            respects_retry_after: true,
            reset_header: Some("X-Sentry-Rate-Limit-Reset".to_owned()),
        },
    }
}

const fn sentry_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: true,
        comment: true,
        close: false,
        close_not_planned: false,
        reopen: false,
        resolve: true,
        resolve_in_commit: true,
        resolve_in_next_release: true,
        unresolve: true,
        counts: true,
        visibility: false,
        webhook_nudge: false,
        conditional_etag: false,
        cross_source_refs: true,
    }
}

fn required_permissions() -> Vec<ProviderPermission> {
    vec![
        ProviderPermission {
            name: "Issue & Event".to_owned(),
            level: "Read & Write".to_owned(),
            reason: "Retrieve errors, events and attachments, post notes, and resolve or unresolve issues."
                .to_owned(),
            required: true,
        },
        ProviderPermission {
            name: "Project".to_owned(),
            level: "Read".to_owned(),
            reason: "List Sentry projects and check repository or release availability.".to_owned(),
            required: true,
        },
        ProviderPermission {
            name: "Organization".to_owned(),
            level: "Read".to_owned(),
            reason: "Discover your organization identity and regional Sentry API host.".to_owned(),
            required: true,
        },
    ]
}

fn sentry_setup_methods() -> Vec<SetupMethodDescriptor> {
    let permissions = required_permissions();
    vec![
        SetupMethodDescriptor {
            kind: core::SetupMethodKind::Token,
            label: "Token".to_owned(),
            attribution: "Comments appear under the integration's name.".to_owned(),
            inputs: vec![core::SetupInputField {
                id: "org".to_owned(),
                label: "Organization slug".to_owned(),
                kind: core::SetupInputKind::Text,
                required: true,
                placeholder: "acme".to_owned(),
                help: "Your Sentry organization slug from the sentry.io URL.".to_owned(),
            }],
            steps: vec![
                "Open your Sentry Organization Settings, then Developer Settings (or Integrations -> Custom Integrations) and choose Create New Integration -> Internal Integration."
                    .to_owned(),
                "Name the integration Checklist and grant Issue & Event: Read & Write, Project: Read, and Organization: Read."
                    .to_owned(),
                "Save the integration and copy the token from the Tokens section.".to_owned(),
                "Paste the token into Checklist; Checklist automatically discovers your organization's regional Sentry API host."
                    .to_owned(),
            ],
            settings_page: Some(core::SettingsPageTemplate {
                label: "Create Sentry internal integration".to_owned(),
                url_template:
                    "https://sentry.io/settings/{org}/developer-settings/new-internal/".to_owned(),
            }),
            permissions: permissions.clone(),
            expiry_note: Some(
                "Internal integration tokens stay active until rotated or revoked in Sentry."
                    .to_owned(),
            ),
        },
        SetupMethodDescriptor {
            kind: core::SetupMethodKind::VaultReference,
            label: "Vault".to_owned(),
            attribution: "Comments appear under the integration's name.".to_owned(),
            inputs: Vec::new(),
            steps: vec![
                "Create a Sentry internal integration with Issue & Event: Read & Write, Project: Read, and Organization: Read."
                    .to_owned(),
                "Store its token in the Fleet secrets vault.".to_owned(),
                "Enter only the secret name so Checklist's integration edge resolves it directly."
                    .to_owned(),
            ],
            settings_page: None,
            permissions,
            expiry_note: None,
        },
    ]
}

fn sentry_actions() -> Vec<ProviderActionDescriptor> {
    vec![
        ProviderActionDescriptor {
            id: "resolve_on_done".to_owned(),
            label: "Resolve error when Done".to_owned(),
            help: "Resolve the Sentry issue (in commit, in next release, or plain) and add a note when the ticket finishes."
                .to_owned(),
            default_enabled: true,
        },
        ProviderActionDescriptor {
            id: "comment_on_cancel".to_owned(),
            label: "Add note when Canceled".to_owned(),
            help: "Post a note on the Sentry issue when the Checklist ticket is canceled."
                .to_owned(),
            default_enabled: true,
        },
        ProviderActionDescriptor {
            id: "unresolve_on_reopen".to_owned(),
            label: "Unresolve when Reopened".to_owned(),
            help: "Reopen a Checklist-resolved Sentry issue if the ticket is reopened.".to_owned(),
            default_enabled: true,
        },
    ]
}

fn sentry_state_labels() -> BTreeMap<NormalizedExternalState, String> {
    BTreeMap::from([
        (NormalizedExternalState::Open, "Unresolved".to_owned()),
        (NormalizedExternalState::Closed, "Resolved".to_owned()),
        (NormalizedExternalState::Resolved, "Resolved".to_owned()),
        (NormalizedExternalState::Ignored, "Ignored".to_owned()),
        (NormalizedExternalState::Unknown, "Unknown".to_owned()),
    ])
}
