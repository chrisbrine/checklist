//! Validated `IntegrationProviderManifest` for Gitea (`docs/external-integrations.md` §1.2–1.3).

use std::collections::BTreeMap;

use checklist_integration_core as core;

/// Stable provider registry identifier for Gitea (§1.3).
pub const GITEA_PROVIDER_ID: &str = "gitea";
/// Pinned Gitea REST API prefix used on every request (§1.3).
pub const GITEA_API_VERSION_PIN: &str = "/api/v1";

/// Build the immutable provider manifest for Gitea (§1.2–1.3).
pub fn gitea_manifest() -> core::IntegrationProviderManifest {
    core::IntegrationProviderManifest {
        id: GITEA_PROVIDER_ID.to_owned(),
        registry_version: core::REGISTRY_VERSION,
        adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
        enabled: true,
        display_name: "Gitea".to_owned(),
        summary: "Issues from Gitea repositories".to_owned(),
        category: core::ProviderCategory::CodeHost,
        item_noun: core::DisplayNoun {
            singular: "issue".to_owned(),
            plural: "issues".to_owned(),
        },
        scope_noun: core::DisplayNoun {
            singular: "repository".to_owned(),
            plural: "repositories".to_owned(),
        },
        scope_placeholder: "owner/repo".to_owned(),
        default_triage_name: "Gitea issues".to_owned(),
        host: core::ProviderHostConfig {
            mode: core::HostMode::Configurable,
            default_host: None,
        },
        host_allowlist_templates: vec!["{host}".to_owned()],
        api_version_pin: core::ApiVersionPin {
            header_name: None,
            version_value: GITEA_API_VERSION_PIN.to_owned(),
        },
        credential_kinds: vec![
            core::CredentialKind::BotToken,
            core::CredentialKind::VaultReference,
        ],
        capabilities: gitea_capabilities(),
        setup_methods: vec![token_setup_method(), vault_setup_method()],
        actions: gitea_actions(),
        state_labels: gitea_state_labels(),
        rate_limit_hints: core::RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 50,
            supports_etag: false,
            respects_retry_after: true,
            reset_header: Some("X-RateLimit-Reset".to_owned()),
        },
    }
}

const fn gitea_capabilities() -> core::ProviderCapabilities {
    core::ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: true,
        comment: true,
        close: true,
        close_not_planned: false,
        reopen: true,
        resolve: false,
        resolve_in_commit: false,
        resolve_in_next_release: false,
        unresolve: false,
        counts: false,
        visibility: true,
        webhook_nudge: true,
        conditional_etag: false,
        cross_source_refs: true,
    }
}

fn host_input_field() -> core::SetupInputField {
    core::SetupInputField {
        id: "host".to_owned(),
        label: "Gitea host".to_owned(),
        kind: core::SetupInputKind::Host,
        required: true,
        placeholder: "git.example.com".to_owned(),
        help: "Hostname of your Gitea server without https:// or a path.".to_owned(),
    }
}

fn required_gitea_permissions() -> Vec<core::ProviderPermission> {
    vec![
        core::ProviderPermission {
            name: "read:repository".to_owned(),
            level: "Read-only".to_owned(),
            reason: "List accessible repositories and inspect issue metadata.".to_owned(),
            required: true,
        },
        core::ProviderPermission {
            name: "write:issue".to_owned(),
            level: "Read and write".to_owned(),
            reason: "Retrieve open issues and post comments or close/reopen finished items."
                .to_owned(),
            required: true,
        },
    ]
}

fn token_setup_method() -> core::SetupMethodDescriptor {
    core::SetupMethodDescriptor {
        kind: core::SetupMethodKind::Token,
        label: "Token".to_owned(),
        attribution: "Comments appear as the user who owns the token. Use a separate bot user."
            .to_owned(),
        inputs: vec![host_input_field()],
        steps: vec![
            "Sign in to your Gitea server as a dedicated bot account (such as checklist-bot)."
                .to_owned(),
            "Open Applications in user settings to create a new access token.".to_owned(),
            "Select the read:repository and write:issue scopes.".to_owned(),
            "Copy the generated token and paste it into Checklist or pipe it via the CLI."
                .to_owned(),
        ],
        settings_page: Some(core::SettingsPageTemplate {
            label: "Open Gitea token settings".to_owned(),
            url_template: "https://{host}/user/settings/applications".to_owned(),
        }),
        permissions: required_gitea_permissions(),
        expiry_note: Some(
            "Gitea access tokens remain valid until revoked or rotated in user settings."
                .to_owned(),
        ),
    }
}

fn vault_setup_method() -> core::SetupMethodDescriptor {
    core::SetupMethodDescriptor {
        kind: core::SetupMethodKind::VaultReference,
        label: "Vault".to_owned(),
        attribution: "Comments appear as the user who owns the token. Use a separate bot user."
            .to_owned(),
        inputs: vec![
            host_input_field(),
            core::SetupInputField {
                id: "vault_secret_name".to_owned(),
                label: "Secret name".to_owned(),
                kind: core::SetupInputKind::Text,
                required: true,
                placeholder: "CHECKLIST_GITEA_TOKEN".to_owned(),
                help: "Name of the Fleet secrets entry storing the checklist-bot token.".to_owned(),
            },
        ],
        steps: vec![
            "Store the dedicated checklist-bot Gitea token in Fleet secrets.".to_owned(),
            "Enter the Gitea host and secret name (never the token value) to connect.".to_owned(),
        ],
        settings_page: None,
        permissions: required_gitea_permissions(),
        expiry_note: None,
    }
}

fn gitea_actions() -> Vec<core::ProviderActionDescriptor> {
    vec![
        core::ProviderActionDescriptor {
            id: "close_on_done".to_owned(),
            label: "Close issue when ticket is Done".to_owned(),
            help: "Closes the Gitea issue and posts an update after review passes.".to_owned(),
            default_enabled: true,
        },
        core::ProviderActionDescriptor {
            id: "comment_on_cancel".to_owned(),
            label: "Comment when ticket is Canceled".to_owned(),
            help: "Posts an update on the Gitea issue when the linked ticket is canceled."
                .to_owned(),
            default_enabled: true,
        },
        core::ProviderActionDescriptor {
            id: "close_on_cancel".to_owned(),
            label: "Close issue when ticket is Canceled".to_owned(),
            help: "Closes the Gitea issue and posts an update when the linked ticket is canceled."
                .to_owned(),
            default_enabled: false,
        },
    ]
}

fn gitea_state_labels() -> BTreeMap<core::NormalizedExternalState, String> {
    BTreeMap::from([
        (core::NormalizedExternalState::Open, "Open".to_owned()),
        (core::NormalizedExternalState::Closed, "Closed".to_owned()),
        (core::NormalizedExternalState::Resolved, "Closed".to_owned()),
        (core::NormalizedExternalState::Ignored, "Closed".to_owned()),
        (core::NormalizedExternalState::Unknown, "Unknown".to_owned()),
    ])
}
