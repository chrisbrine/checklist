//! Shared fake provider and PG 19 helpers for `checklist-integration-intake` integration tests.

mod db;

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    ApiVersionPin, CredentialKind, DisplayNoun, ExternalActor, ExternalComment, ExternalItem,
    ExternalItemCounts, ExternalScope, ExternalVisibility, FakeAttachmentBehavior,
    FakeCredentialBehavior, FakeIssueSource, FakeItemRecord, FakeSourceConfig, HostMode,
    IntegrationProviderManifest, IntegrationProviderRegistry, NormalizedExternalState,
    ProviderCapabilities, ProviderCategory, ProviderHostConfig, ProviderPermission,
    REGISTRY_VERSION, RateLimitHints, ResolvedCredential, SetupMethodDescriptor, SetupMethodKind,
    ValidatedAccount,
};
use checklist_integration_intake::{
    AttachmentStager, EdgeItemFetcher, IntegrationIntakeService, IssueSourceFetcher,
    MemoryAttachmentStager,
};
use checklist_store_core::Primary;
use serde_json::json;
use time::{Duration, OffsetDateTime};

pub(crate) use db::{TempDb, conn_input, link_input};

pub(crate) type IntakeServiceParts = (
    IntegrationIntakeService,
    Arc<IntegrationProviderRegistry>,
    Arc<dyn EdgeItemFetcher>,
    Arc<MemoryAttachmentStager>,
);

pub(crate) fn build_intake_parts(
    primary: &Arc<Primary>,
    sources: Vec<Arc<FakeIssueSource>>,
    creds: BTreeMap<String, ResolvedCredential>,
) -> IntakeServiceParts {
    let mut builder = IntegrationProviderRegistry::builder();
    for src in sources {
        builder = builder.register_source(src).unwrap();
    }
    let registry = Arc::new(builder.build());
    let fetcher: Arc<dyn EdgeItemFetcher> =
        Arc::new(IssueSourceFetcher::new(Arc::clone(&registry), creds));
    let stager = Arc::new(MemoryAttachmentStager::new());
    let service = IntegrationIntakeService::new(
        Arc::clone(primary),
        Arc::clone(&registry),
        Arc::clone(&fetcher),
        Arc::clone(&stager) as Arc<dyn AttachmentStager>,
    );
    (service, registry, fetcher, stager)
}

pub(crate) fn fake_manifest(
    id: &str,
    display_name: &str,
    default_triage_name: &str,
    host: &str,
    allowlist: &[&str],
) -> IntegrationProviderManifest {
    let is_sentry = id == "sentry";
    IntegrationProviderManifest {
        id: id.into(),
        registry_version: REGISTRY_VERSION,
        adapter_version: "1.0.0".into(),
        enabled: true,
        display_name: display_name.into(),
        summary: format!("{display_name} fake provider"),
        category: if is_sentry {
            ProviderCategory::ErrorMonitor
        } else {
            ProviderCategory::CodeHost
        },
        item_noun: DisplayNoun {
            singular: if is_sentry { "error" } else { "issue" }.into(),
            plural: if is_sentry { "errors" } else { "issues" }.into(),
        },
        scope_noun: DisplayNoun {
            singular: "scope".into(),
            plural: "scopes".into(),
        },
        scope_placeholder: "owner/repo".into(),
        default_triage_name: default_triage_name.into(),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some(host.into()),
        },
        host_allowlist_templates: allowlist.iter().map(|h| (*h).to_owned()).collect(),
        api_version_pin: ApiVersionPin {
            header_name: None,
            version_value: "v1".into(),
        },
        credential_kinds: vec![if is_sentry {
            CredentialKind::InternalIntegrationToken
        } else {
            CredentialKind::FineGrainedPat
        }],
        capabilities: fake_capabilities(is_sentry),
        setup_methods: vec![fake_setup_method()],
        actions: Vec::new(),
        state_labels: fake_state_labels(),
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 50,
            supports_etag: !is_sentry,
            respects_retry_after: true,
            reset_header: None,
        },
    }
}

fn fake_capabilities(is_sentry: bool) -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: true,
        comment: true,
        close: !is_sentry,
        reopen: !is_sentry,
        resolve: is_sentry,
        unresolve: is_sentry,
        counts: is_sentry,
        visibility: !is_sentry,
        conditional_etag: !is_sentry,
        cross_source_refs: true,
        ..Default::default()
    }
}

fn fake_setup_method() -> SetupMethodDescriptor {
    SetupMethodDescriptor {
        kind: SetupMethodKind::Token,
        label: "Token".into(),
        attribution: "Comments appear as bot.".into(),
        inputs: Vec::new(),
        steps: vec!["Provide API token.".into()],
        settings_page: None,
        permissions: vec![ProviderPermission {
            name: "Issues".into(),
            level: "write".into(),
            reason: "Read and update issues".into(),
            required: true,
        }],
        expiry_note: None,
    }
}

fn fake_state_labels() -> BTreeMap<NormalizedExternalState, String> {
    BTreeMap::from([
        (NormalizedExternalState::Open, "Open".into()),
        (NormalizedExternalState::Closed, "Closed".into()),
        (NormalizedExternalState::Resolved, "Resolved".into()),
        (NormalizedExternalState::Ignored, "Ignored".into()),
        (NormalizedExternalState::Unknown, "Unknown".into()),
    ])
}

pub(crate) fn valid_fake_config(
    secret: &str,
    host: &str,
    scope: &str,
    items: Vec<FakeItemRecord>,
    attachments: BTreeMap<String, FakeAttachmentBehavior>,
) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials.insert(
        secret.into(),
        FakeCredentialBehavior::Valid {
            account: ValidatedAccount {
                account_display: "bot".into(),
                host: host.into(),
                resolved_api_host: None,
                granted_scopes: vec!["issues:write".into()],
                missing_permissions: Vec::new(),
                permission_summary: "ok".into(),
                expires_at: None,
            },
        },
    );
    cfg.scopes.push(ExternalScope {
        canonical_id: scope.into(),
        display_name: scope.into(),
        visibility: ExternalVisibility::Private,
        host: host.into(),
        metadata: BTreeMap::new(),
    });
    cfg.items.insert(scope.into(), items);
    cfg.attachments = attachments;
    cfg
}

pub(crate) fn make_github_item(
    scope: &str,
    id: &str,
    title: &str,
    body: &str,
    created_at: OffsetDateTime,
) -> ExternalItem {
    let actor = |handle: &str| ExternalActor {
        handle: handle.into(),
        display_name: None,
        is_bot: false,
    };
    ExternalItem {
        provider_id: "github".into(),
        host: "github.com".into(),
        external_scope: scope.into(),
        external_id: id.into(),
        external_key: format!("{scope}#{id}"),
        short_ref: format!("#{id}"),
        url: format!("https://github.com/{scope}/issues/{id}"),
        title: title.into(),
        body_markdown: body.into(),
        normalized_state: NormalizedExternalState::Open,
        state_label: "Open".into(),
        state_reason: None,
        visibility: ExternalVisibility::Private,
        author: actor("reporter"),
        assignees: vec![actor("dev1")],
        labels: vec!["bug".into(), "priority:high".into()],
        milestone: Some("v1.2".into()),
        issue_type: None,
        created_at,
        updated_at: created_at + Duration::minutes(1),
        observed_at: OffsetDateTime::now_utc(),
        counts: Some(ExternalItemCounts {
            events: None,
            users: None,
            last_seen_at: None,
            comments: Some(1),
            reactions: Some(4),
        }),
        comments: vec![ExternalComment {
            external_comment_id: format!("c-{id}"),
            author: actor("commenter"),
            body_markdown: "Confirmed on macOS 15.".into(),
            created_at: created_at + Duration::seconds(30),
            updated_at: None,
            checklist_marker: None,
        }],
        timeline_refs: Vec::new(),
        attachments: Vec::new(),
        regression_of_resolved: false,
        kind_hint: None,
        priority_hint: None,
        raw_payloads: BTreeMap::from([("issue".into(), json!({"id": id, "title": title}))]),
    }
}
