//! Shared offline manifest and scenario fixtures for `checklist-integration-core` tests.

mod seed;

use std::collections::BTreeMap;

use checklist_integration_core::{
    ApiVersionPin, CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, DisplayNoun, EdgeRequestContext,
    ExternalAction, ExternalActionKind, ExternalScope, ExternalVisibility, FakeIssueSource,
    HostMode, IntegrationProviderManifest, LinkCursorState, LinkMappingConfig,
    NormalizedExternalState, ProviderActionDescriptor, ProviderCapabilities, ProviderCategory,
    ProviderHostConfig, ProviderPermission, REGISTRY_VERSION, RateLimitHints, ResolvedCredential,
    SettingsPageTemplate, SetupInputField, SetupInputKind, SetupMethodDescriptor, SetupMethodKind,
    conformance::ConformanceScenario,
};
use time::OffsetDateTime;

pub(crate) fn fixed_time(offset_seconds: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_766_760_000 + offset_seconds).expect("valid timestamp")
}

fn sample_state_labels() -> BTreeMap<NormalizedExternalState, String> {
    BTreeMap::from([
        (NormalizedExternalState::Open, "Open".to_owned()),
        (NormalizedExternalState::Closed, "Closed".to_owned()),
        (NormalizedExternalState::Resolved, "Resolved".to_owned()),
        (NormalizedExternalState::Ignored, "Ignored".to_owned()),
        (NormalizedExternalState::Unknown, "Unknown".to_owned()),
    ])
}

fn sample_capabilities(category: ProviderCategory) -> ProviderCapabilities {
    let is_code_host = category == ProviderCategory::CodeHost;
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: true,
        comment: true,
        close: true,
        close_not_planned: is_code_host,
        reopen: true,
        resolve: !is_code_host,
        resolve_in_commit: false,
        resolve_in_next_release: false,
        unresolve: !is_code_host,
        counts: true,
        visibility: true,
        webhook_nudge: true,
        conditional_etag: true,
        cross_source_refs: true,
    }
}

pub(crate) fn sample_manifest(
    id: &str,
    host: &str,
    category: ProviderCategory,
) -> IntegrationProviderManifest {
    sample_manifest_with_mode(id, host, category, HostMode::Fixed)
}

pub(crate) fn sample_manifest_with_mode(
    id: &str,
    host: &str,
    category: ProviderCategory,
    mode: HostMode,
) -> IntegrationProviderManifest {
    let mut manifest = IntegrationProviderManifest {
        id: id.to_owned(),
        registry_version: REGISTRY_VERSION,
        adapter_version: "1.0.0".to_owned(),
        enabled: true,
        display_name: format!("Provider {id}"),
        summary: "Issues from external source".to_owned(),
        category,
        item_noun: DisplayNoun {
            singular: "issue".to_owned(),
            plural: "issues".to_owned(),
        },
        scope_noun: DisplayNoun {
            singular: "repository".to_owned(),
            plural: "repositories".to_owned(),
        },
        scope_placeholder: "owner/repo".to_owned(),
        default_triage_name: format!("{id} issues"),
        host: ProviderHostConfig {
            mode,
            default_host: (mode == HostMode::Fixed).then(|| host.to_owned()),
        },
        host_allowlist_templates: vec![host.to_owned(), format!("files.{host}")],
        api_version_pin: ApiVersionPin {
            header_name: Some("X-Provider-Api-Version".to_owned()),
            version_value: "2026-01-01".to_owned(),
        },
        credential_kinds: vec![
            CredentialKind::FineGrainedPat,
            CredentialKind::VaultReference,
        ],
        capabilities: sample_capabilities(category),
        setup_methods: sample_setup_methods(host),
        actions: vec![ProviderActionDescriptor {
            id: "close_on_done".to_owned(),
            label: "Close when Done".to_owned(),
            help: "Closes the external item after review passes.".to_owned(),
            default_enabled: true,
        }],
        state_labels: sample_state_labels(),
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 25,
            supports_etag: true,
            respects_retry_after: true,
            reset_header: Some("X-RateLimit-Reset".to_owned()),
        },
    };
    if mode == HostMode::Configurable {
        apply_configurable_host(&mut manifest);
    }
    manifest
}

fn apply_configurable_host(manifest: &mut IntegrationProviderManifest) {
    manifest.host_allowlist_templates = vec!["{host}".to_owned(), "*.sentry.io".to_owned()];
    manifest.setup_methods[0].inputs = vec![SetupInputField {
        id: "host".to_owned(),
        label: "Host".to_owned(),
        kind: SetupInputKind::Host,
        required: true,
        placeholder: "git.example.test".to_owned(),
        help: "Hostname of your server.".to_owned(),
    }];
    manifest.setup_methods[0]
        .settings_page
        .as_mut()
        .unwrap()
        .url_template = "https://{host}/user/settings/applications".to_owned();
}

fn sample_setup_methods(host: &str) -> Vec<SetupMethodDescriptor> {
    vec![
        SetupMethodDescriptor {
            kind: SetupMethodKind::Token,
            label: "Token".to_owned(),
            attribution: "Comments appear under your own account.".to_owned(),
            inputs: vec![SetupInputField {
                id: "org".to_owned(),
                label: "Organization".to_owned(),
                kind: SetupInputKind::Text,
                required: false,
                placeholder: "acme".to_owned(),
                help: "Optional organization slug.".to_owned(),
            }],
            steps: vec![
                "Create a scoped token with issue read and write access.".to_owned(),
                "Paste the token once into Checklist.".to_owned(),
            ],
            settings_page: Some(SettingsPageTemplate {
                label: "Open token settings".to_owned(),
                url_template: format!("https://{host}/settings/tokens?org={{org}}"),
            }),
            permissions: vec![ProviderPermission {
                name: "Issues".to_owned(),
                level: "Read and write".to_owned(),
                reason: "Retrieve open issues and close them when Done.".to_owned(),
                required: true,
            }],
            expiry_note: Some("Tokens expire after 90 days.".to_owned()),
        },
        SetupMethodDescriptor {
            kind: SetupMethodKind::VaultReference,
            label: "Vault".to_owned(),
            attribution: "Comments appear under the vaulted bot account.".to_owned(),
            inputs: vec![],
            steps: vec!["Enter the secret name stored in the Fleet vault.".to_owned()],
            settings_page: None,
            permissions: vec![],
            expiry_note: None,
        },
    ]
}

pub(crate) fn build_fake_and_scenario(
    provider_id: &str,
    host: &str,
    category: ProviderCategory,
) -> (FakeIssueSource, ConformanceScenario) {
    let manifest = sample_manifest(provider_id, host, category);
    let primary_scope = make_scope("acme/sudoku", ExternalVisibility::Private, host);
    let secondary_scope = make_scope("acme/portal", ExternalVisibility::Public, host);
    let rate_limited_scope = make_scope("acme/busy", ExternalVisibility::Private, host);
    let scopes = vec![
        primary_scope.clone(),
        secondary_scope,
        rate_limited_scope.clone(),
    ];
    let config = seed::build_seed_config(provider_id, host, scopes);
    let scenario = build_scenario(host, primary_scope, rate_limited_scope, category);
    (FakeIssueSource::new(manifest, config), scenario)
}

fn make_scope(id: &str, visibility: ExternalVisibility, host: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: id.to_owned(),
        display_name: id.to_owned(),
        visibility,
        host: host.to_owned(),
        metadata: BTreeMap::new(),
    }
}

fn cred(secret: &str, host: &str) -> ResolvedCredential {
    ResolvedCredential::new(CredentialKind::FineGrainedPat, secret, host)
}

fn build_scenario(
    host: &str,
    primary_scope: ExternalScope,
    rate_limited_scope: ExternalScope,
    category: ProviderCategory,
) -> ConformanceScenario {
    let action_kind = if category == ProviderCategory::CodeHost {
        ExternalActionKind::CloseCompleted
    } else {
        ExternalActionKind::Resolve
    };
    ConformanceScenario {
        ctx: EdgeRequestContext {
            correlation_id: "corr-conformance-1".to_owned(),
            host: host.to_owned(),
            observed_at: fixed_time(300),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        },
        valid_credential: cred("tok-valid", host),
        rejected_credential: cred("tok-rejected", host),
        expired_credential: cred("tok-expired", host),
        missing_permissions_credential: cred("tok-missing-perms", host),
        expected_missing_permissions: vec!["Issues:write".to_owned(), "Metadata:read".to_owned()],
        approval_pending_credential: Some(cred("tok-pending", host)),
        installation_missing_credential: Some(cred("tok-no-install", host)),
        scope_query: Some("portal".to_owned()),
        expected_min_scopes: 3,
        primary_scope,
        cursor_before_overlap: LinkCursorState {
            since_timestamp: Some(fixed_time(0)),
            opaque_cursor: None,
            etag: None,
        },
        expected_changed_ids: vec![
            "item-101".to_owned(),
            "item-102".to_owned(),
            "item-big".to_owned(),
        ],
        excluded_pr_ids: vec!["pr-103".to_owned()],
        etag_cursor: Some(LinkCursorState {
            since_timestamp: Some(fixed_time(0)),
            opaque_cursor: None,
            etag: Some("\"etag-v1\"".to_owned()),
        }),
        full_item_id: "item-101".to_owned(),
        missing_or_transferred_item_id: "item-404".to_owned(),
        rate_limited_scope,
        action_item_id: "item-102".to_owned(),
        action: ExternalAction {
            kind: action_kind,
            idempotency_marker: "act_0194f000_deadbeef".to_owned(),
            comment_body: "Fixed in a1b2c3d.".to_owned(),
            commit_sha: Some("a1b2c3d".to_owned()),
            resolve_preference: None,
        },
        oversized_item_id: "item-big".to_owned(),
        attachment_max_bytes: 1024,
        mapping_config: LinkMappingConfig::default(),
    }
}
