//! `FakeIssueSource` manifests, item factories and comment builders for `CL-750` tests.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ApiVersionPin, CredentialKind, DisplayNoun, EdgeRequestContext, ExternalActor, ExternalComment,
    ExternalItem, ExternalItemCounts, ExternalScope, ExternalVisibility, FakeCredentialBehavior,
    FakeIssueSource, FakeItemRecord, FakeSourceConfig, HostMode, IntegrationProviderManifest,
    IssueSource, NormalizedExternalState, ProviderCapabilities, ProviderCategory,
    ProviderHostConfig, RateLimitHints, ResolvedCredential, ValidatedAccount,
};
use serde_json::json;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

pub(crate) fn fake_manifest(
    provider_id: &str,
    category: ProviderCategory,
) -> IntegrationProviderManifest {
    let mut state_labels = BTreeMap::new();
    for (state, label) in [
        (NormalizedExternalState::Open, "Open"),
        (NormalizedExternalState::Closed, "Closed"),
        (NormalizedExternalState::Resolved, "Resolved"),
        (NormalizedExternalState::Ignored, "Ignored"),
        (NormalizedExternalState::Unknown, "Unknown"),
    ] {
        state_labels.insert(state, label.into());
    }
    IntegrationProviderManifest {
        id: provider_id.into(),
        registry_version: 1,
        adapter_version: "0.1.0".into(),
        enabled: true,
        display_name: if provider_id == "sentry" {
            "Sentry"
        } else {
            "GitHub"
        }
        .into(),
        summary: "Test provider".into(),
        category,
        item_noun: DisplayNoun {
            singular: "issue".into(),
            plural: "issues".into(),
        },
        scope_noun: DisplayNoun {
            singular: "repo".into(),
            plural: "repos".into(),
        },
        scope_placeholder: "owner/repo".into(),
        default_triage_name: format!("{provider_id} issues"),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some("example.test".into()),
        },
        host_allowlist_templates: vec!["example.test".into()],
        api_version_pin: ApiVersionPin {
            header_name: None,
            version_value: "v1".into(),
        },
        credential_kinds: vec![CredentialKind::FineGrainedPat],
        capabilities: full_test_capabilities(),
        setup_methods: Vec::new(),
        actions: Vec::new(),
        state_labels,
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 25,
            supports_etag: false,
            respects_retry_after: true,
            reset_header: None,
        },
    }
}

fn full_test_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        comment: true,
        close: true,
        close_not_planned: true,
        reopen: true,
        resolve: true,
        unresolve: true,
        counts: true,
        ..ProviderCapabilities::default()
    }
}

pub(crate) fn build_fake_source(
    provider_id: &str,
    category: ProviderCategory,
    scope: ExternalScope,
    items: Vec<ExternalItem>,
    bracketed_marker: bool,
) -> FakeIssueSource {
    let mut cfg = FakeSourceConfig {
        use_bracketed_marker: bracketed_marker,
        ..FakeSourceConfig::default()
    };
    cfg.credentials.insert(
        "test-token".into(),
        FakeCredentialBehavior::Valid {
            account: ValidatedAccount {
                account_display: "bot".into(),
                host: scope.host.clone(),
                resolved_api_host: None,
                granted_scopes: vec!["issues:write".into()],
                missing_permissions: Vec::new(),
                permission_summary: "ok".into(),
                expires_at: None,
            },
        },
    );
    cfg.items.insert(
        scope.canonical_id.clone(),
        items
            .into_iter()
            .map(|item| FakeItemRecord {
                item,
                is_pull_request: false,
                deleted_or_transferred: false,
            })
            .collect(),
    );
    cfg.scopes.push(scope);
    FakeIssueSource::new(fake_manifest(provider_id, category), cfg)
}

pub(crate) async fn fetch_from_fake(
    source: &FakeIssueSource,
    scope: &ExternalScope,
    external_id: &str,
    observed_at: OffsetDateTime,
) -> ExternalItem {
    let ctx = EdgeRequestContext {
        correlation_id: "test-corr".into(),
        host: scope.host.clone(),
        observed_at,
        max_response_bytes: 8 * 1024 * 1024,
    };
    let cred = ResolvedCredential::new(CredentialKind::FineGrainedPat, "test-token", &scope.host);
    source
        .fetch_item_full(&ctx, &cred, scope, external_id)
        .await
        .unwrap()
}

pub(crate) fn sample_item(
    provider_id: &str,
    host: &str,
    scope: &str,
    external_id: &str,
    updated_at: OffsetDateTime,
) -> ExternalItem {
    let created = (updated_at - Duration::hours(1)).format(&Rfc3339).unwrap();
    let stamp = updated_at.format(&Rfc3339).unwrap();
    let payload = json!({
        "provider_id": provider_id,
        "host": host,
        "external_scope": scope,
        "external_id": external_id,
        "external_key": format!("{scope}#{external_id}"),
        "short_ref": format!("#{external_id}"),
        "url": format!("https://{host}/{scope}/issues/{external_id}"),
        "title": format!("Issue {external_id}"),
        "body_markdown": "Initial description",
        "normalized_state": "open",
        "state_label": "Open",
        "visibility": "private",
        "author": { "handle": "alice" },
        "labels": ["bug", "triage"],
        "created_at": created,
        "updated_at": stamp,
        "observed_at": stamp,
    });
    serde_json::from_value(payload).unwrap()
}

pub(crate) fn make_comment(
    id: &str,
    author: &str,
    body: &str,
    at: OffsetDateTime,
) -> ExternalComment {
    ExternalComment {
        external_comment_id: id.into(),
        author: ExternalActor {
            handle: author.into(),
            display_name: None,
            is_bot: false,
        },
        body_markdown: body.into(),
        created_at: at,
        updated_at: Some(at),
        checklist_marker: None,
    }
}

pub(crate) fn sample_scope(host: &str, canonical_id: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: canonical_id.into(),
        display_name: canonical_id.into(),
        visibility: ExternalVisibility::Private,
        host: host.into(),
        metadata: BTreeMap::new(),
    }
}

pub(crate) fn sentry_counts(events: u64, users: u64, at: OffsetDateTime) -> ExternalItemCounts {
    ExternalItemCounts {
        events: Some(events),
        users: Some(users),
        last_seen_at: Some(at),
        comments: None,
        reactions: None,
    }
}
