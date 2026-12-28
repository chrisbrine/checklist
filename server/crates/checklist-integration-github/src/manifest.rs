//! Static validated `IntegrationProviderManifest` for GitHub (`docs/external-integrations.md` §1.2–1.3).

use std::collections::BTreeMap;

use checklist_integration_core as core;
use core::manifest::{
    ApiVersionPin, CredentialKind, DisplayNoun, HostMode, IntegrationProviderManifest,
    ProviderActionDescriptor, ProviderCapabilities, ProviderCategory, ProviderHostConfig,
    ProviderPermission, REGISTRY_VERSION, RateLimitHints, SettingsPageTemplate, SetupInputField,
    SetupInputKind, SetupMethodDescriptor, SetupMethodKind,
};
use core::model::NormalizedExternalState;

use crate::app_manifest::{
    GitHubAppManifestRequest, build_app_manifest, manifest_registration_url,
};

/// Stable provider registry identifier for GitHub (§1.3).
pub const GITHUB_PROVIDER_ID: &str = "github";
/// Pinned GitHub REST API version sent in `X-GitHub-Api-Version` (§1.3).
pub const GITHUB_API_VERSION: &str = "2022-11-28";
/// Default production GitHub REST API base URL (§1.3).
pub const GITHUB_DEFAULT_API_BASE_URL: &str = "https://api.github.com";

/// Build the immutable provider manifest for GitHub (§1.2–1.3).
pub fn github_manifest() -> IntegrationProviderManifest {
    IntegrationProviderManifest {
        id: GITHUB_PROVIDER_ID.to_owned(),
        registry_version: REGISTRY_VERSION,
        adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
        enabled: true,
        display_name: "GitHub".to_owned(),
        summary: "Issues from repositories".to_owned(),
        category: ProviderCategory::CodeHost,
        item_noun: DisplayNoun {
            singular: "issue".to_owned(),
            plural: "issues".to_owned(),
        },
        scope_noun: DisplayNoun {
            singular: "repository".to_owned(),
            plural: "repositories".to_owned(),
        },
        scope_placeholder: "owner/repo".to_owned(),
        default_triage_name: "GitHub issues".to_owned(),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some("api.github.com".to_owned()),
        },
        host_allowlist_templates: github_host_allowlist(),
        api_version_pin: ApiVersionPin {
            header_name: Some("X-GitHub-Api-Version".to_owned()),
            version_value: GITHUB_API_VERSION.to_owned(),
        },
        credential_kinds: vec![
            CredentialKind::GithubAppInstallation,
            CredentialKind::FineGrainedPat,
            CredentialKind::OauthToken,
            CredentialKind::VaultReference,
        ],
        capabilities: github_capabilities(),
        setup_methods: github_setup_methods(),
        actions: github_actions(),
        state_labels: github_state_labels(),
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 100,
            supports_etag: true,
            respects_retry_after: true,
            reset_header: Some("X-RateLimit-Reset".to_owned()),
        },
    }
}

fn github_host_allowlist() -> Vec<String> {
    vec![
        "api.github.com".to_owned(),
        "github.com".to_owned(),
        "objects.githubusercontent.com".to_owned(),
        "user-images.githubusercontent.com".to_owned(),
        "private-user-images.githubusercontent.com".to_owned(),
    ]
}

const fn github_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: true,
        comment: true,
        close: true,
        close_not_planned: true,
        reopen: true,
        resolve: false,
        resolve_in_commit: false,
        resolve_in_next_release: false,
        unresolve: false,
        counts: false,
        visibility: true,
        webhook_nudge: false,
        conditional_etag: true,
        cross_source_refs: true,
    }
}

fn required_permissions() -> Vec<ProviderPermission> {
    let sample_manifest = build_app_manifest(&GitHubAppManifestRequest {
        app_name: "Checklist".to_owned(),
        homepage_url: "https://github.com".to_owned(),
        redirect_url: "http://127.0.0.1:8080/callback".to_owned(),
    })
    .ok();
    let issues_level = permission_level_label(
        sample_manifest
            .as_ref()
            .and_then(|m| m.default_permissions.get("issues"))
            .map(String::as_str),
        "Read and write",
    );
    let metadata_level = permission_level_label(
        sample_manifest
            .as_ref()
            .and_then(|m| m.default_permissions.get("metadata"))
            .map(String::as_str),
        "Read-only",
    );
    vec![
        ProviderPermission {
            name: "Issues".to_owned(),
            level: issues_level.to_owned(),
            reason: "Retrieve open issues and post updates or close issues when tickets finish."
                .to_owned(),
            required: true,
        },
        ProviderPermission {
            name: "Metadata".to_owned(),
            level: metadata_level.to_owned(),
            reason: "List repositories accessible to this GitHub account.".to_owned(),
            required: true,
        },
    ]
}

fn permission_level_label(level: Option<&str>, fallback: &'static str) -> &'static str {
    match level {
        Some(v) if v.eq_ignore_ascii_case("write") => "Read and write",
        Some(v) if v.eq_ignore_ascii_case("read") => "Read-only",
        _ => fallback,
    }
}

fn github_setup_methods() -> Vec<SetupMethodDescriptor> {
    vec![
        app_flow_setup_method(),
        token_setup_method(),
        vault_setup_method(),
    ]
}

fn app_flow_setup_method() -> SetupMethodDescriptor {
    SetupMethodDescriptor {
        kind: SetupMethodKind::AppFlow,
        label: "GitHub App".to_owned(),
        attribution: "Comments appear as the Checklist app.".to_owned(),
        inputs: vec![SetupInputField {
            id: "organization".to_owned(),
            label: "Organization (optional)".to_owned(),
            kind: SetupInputKind::Text,
            required: false,
            placeholder: "acme".to_owned(),
            help: "Leave blank to register the app under your personal GitHub account.".to_owned(),
        }],
        steps: vec![
            "Start GitHub App setup to register a private Checklist app with no webhooks."
                .to_owned(),
            "Confirm Issues (read and write) and Metadata (read) permissions on GitHub.".to_owned(),
            "Install the Checklist app on the repositories you want to track.".to_owned(),
            "Return to Checklist to verify the installation and link repositories.".to_owned(),
        ],
        settings_page: Some(SettingsPageTemplate {
            label: "Create GitHub App".to_owned(),
            url_template: manifest_registration_url(None)
                .unwrap_or_else(|_| "https://github.com/settings/apps/new".to_owned()),
        }),
        permissions: required_permissions(),
        expiry_note: Some(
            "Installation tokens renew automatically from the stored app private key.".to_owned(),
        ),
    }
}

fn token_setup_method() -> SetupMethodDescriptor {
    SetupMethodDescriptor {
        kind: SetupMethodKind::Token,
        label: "Token".to_owned(),
        attribution: "Comments appear under your own account.".to_owned(),
        inputs: Vec::new(),
        steps: vec![
            "Open GitHub fine-grained personal access token settings.".to_owned(),
            "Select the repositories Checklist should access.".to_owned(),
            "Grant Issues (read and write) and Metadata (read) permissions.".to_owned(),
            "Generate the token and paste it into Checklist or pipe it via the CLI.".to_owned(),
        ],
        settings_page: Some(SettingsPageTemplate {
            label: "Create fine-grained token".to_owned(),
            url_template:
                "https://github.com/settings/personal-access-tokens/new?name=Checklist&issues=write"
                    .to_owned(),
        }),
        permissions: required_permissions(),
        expiry_note: Some(
            "Fine-grained personal access tokens expire on their chosen date and must be rotated."
                .to_owned(),
        ),
    }
}

fn vault_setup_method() -> SetupMethodDescriptor {
    SetupMethodDescriptor {
        kind: SetupMethodKind::VaultReference,
        label: "Vault".to_owned(),
        attribution:
            "Comments appear as the Checklist app or token owner stored in the referenced secret."
                .to_owned(),
        inputs: vec![SetupInputField {
            id: "vault_secret_name".to_owned(),
            label: "Secret name".to_owned(),
            kind: SetupInputKind::Text,
            required: true,
            placeholder: "CHECKLIST_GITHUB_APP".to_owned(),
            help: "Name of the Fleet secrets entry storing the GitHub App JSON or token."
                .to_owned(),
        }],
        steps: vec![
            "Store the GitHub App credentials or fine-grained token in Fleet secrets.".to_owned(),
            "Enter only the secret name (never the secret value) to connect.".to_owned(),
        ],
        settings_page: None,
        permissions: required_permissions(),
        expiry_note: None,
    }
}

fn github_actions() -> Vec<ProviderActionDescriptor> {
    vec![
        ProviderActionDescriptor {
            id: "close_on_done".to_owned(),
            label: "Close issue as completed when ticket is Done".to_owned(),
            help: "Closes the GitHub issue as completed and posts a comment after review passes."
                .to_owned(),
            default_enabled: true,
        },
        ProviderActionDescriptor {
            id: "comment_on_cancel".to_owned(),
            label: "Comment when ticket is Canceled".to_owned(),
            help: "Posts an update on the GitHub issue when the linked ticket is canceled."
                .to_owned(),
            default_enabled: true,
        },
        ProviderActionDescriptor {
            id: "close_on_cancel".to_owned(),
            label: "Close issue as not planned when ticket is Canceled".to_owned(),
            help: "Closes the GitHub issue as not planned when the linked ticket is canceled."
                .to_owned(),
            default_enabled: false,
        },
    ]
}

fn github_state_labels() -> BTreeMap<NormalizedExternalState, String> {
    BTreeMap::from([
        (NormalizedExternalState::Open, "Open".to_owned()),
        (NormalizedExternalState::Closed, "Closed".to_owned()),
        (NormalizedExternalState::Resolved, "Closed".to_owned()),
        (
            NormalizedExternalState::Ignored,
            "Closed (not planned)".to_owned(),
        ),
        (NormalizedExternalState::Unknown, "Unknown".to_owned()),
    ])
}
