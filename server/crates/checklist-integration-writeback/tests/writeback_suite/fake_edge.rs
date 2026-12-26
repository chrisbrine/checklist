//! In-memory `FakeEdgeExecutor` backed by `FakeIssueSource` for `CL-749` tests.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use checklist_integration_core::{
    ApiVersionPin, CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, DisplayNoun, EdgeRequestContext,
    ExternalActionReceipt, ExternalActor, ExternalItem, ExternalScope, ExternalVisibility,
    FakeCredentialBehavior, FakeIssueSource, FakeItemRecord, FakeSourceConfig, HostMode,
    IntegrationProviderManifest, IntegrationProviderRegistry, IssueSource, NormalizedExternalState,
    ProviderActionDescriptor, ProviderCapabilities, ProviderCategory, ProviderHostConfig,
    ProviderPermission, REGISTRY_VERSION, RateLimitHints, ResolvedCredential, SettingsPageTemplate,
    SetupMethodDescriptor, SetupMethodKind, SourceError, ValidatedAccount,
};
use checklist_integration_edge::EdgeClientError;
use checklist_integration_writeback::{
    EdgeActionExecutor, EdgeActionRequest, ExecutorFuture, WritebackOutboxWorker,
    WritebackWorkerConfig,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::fixture::PgFixture;

const FAKE_SECRET: &str = "fake-valid-token";

pub(crate) struct FakeEdgeExecutor {
    sources: BTreeMap<String, Arc<FakeIssueSource>>,
    scripted_errors: Mutex<VecDeque<EdgeClientError>>,
    calls: Mutex<Vec<EdgeActionRequest>>,
}

impl FakeEdgeExecutor {
    pub(crate) fn new(sources: Vec<Arc<FakeIssueSource>>) -> Self {
        let map = sources
            .into_iter()
            .map(|src| (src.manifest().id.clone(), src))
            .collect();
        Self {
            sources: map,
            scripted_errors: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn push_error(&self, err: EdgeClientError) {
        self.scripted_errors.lock().unwrap().push_back(err);
    }

    pub(crate) fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub(crate) async fn fetch_item(
        &self,
        provider_id: &str,
        scope: &ExternalScope,
        external_id: &str,
    ) -> ExternalItem {
        let src = Arc::clone(self.sources.get(provider_id).unwrap());
        let ctx = EdgeRequestContext {
            correlation_id: Uuid::new_v4().to_string(),
            host: scope.host.clone(),
            observed_at: OffsetDateTime::now_utc(),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        };
        let cred =
            ResolvedCredential::new(CredentialKind::FineGrainedPat, FAKE_SECRET, &scope.host);
        src.fetch_item_full(&ctx, &cred, scope, external_id)
            .await
            .unwrap()
    }
    async fn execute_action(
        &self,
        request: EdgeActionRequest,
    ) -> Result<ExternalActionReceipt, EdgeClientError> {
        self.calls.lock().unwrap().push(request.clone());
        if let Some(err) = self.scripted_errors.lock().unwrap().pop_front() {
            return Err(err);
        }
        let src = self
            .sources
            .get(&request.provider_id)
            .map(Arc::clone)
            .ok_or(EdgeClientError::InvalidResponse)?;
        let ctx = EdgeRequestContext {
            correlation_id: request.correlation_id,
            host: request.host.clone(),
            observed_at: OffsetDateTime::now_utc(),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        };
        let cred =
            ResolvedCredential::new(CredentialKind::FineGrainedPat, FAKE_SECRET, &request.host);
        src.apply_action(
            &ctx,
            &cred,
            &request.scope,
            &request.external_id,
            &request.action,
        )
        .await
        .map_err(map_source_err)
    }
}

impl EdgeActionExecutor for FakeEdgeExecutor {
    fn apply_action<'a>(
        &'a self,
        request: EdgeActionRequest,
    ) -> ExecutorFuture<'a, Result<ExternalActionReceipt, EdgeClientError>> {
        Box::pin(self.execute_action(request))
    }
}

pub(crate) fn build_test_harness(
    fx: &PgFixture,
    gh_scope: &str,
    gh_ids: &[&str],
    sentry_scope: &str,
    sentry_ids: &[&str],
) -> (
    Arc<IntegrationProviderRegistry>,
    Arc<FakeEdgeExecutor>,
    WritebackOutboxWorker<FakeEdgeExecutor>,
) {
    let gh = Arc::new(make_fake_source(
        provider_manifest("github", "github.com", ProviderCategory::CodeHost),
        gh_scope,
        gh_ids,
        false,
    ));
    let sentry = Arc::new(make_fake_source(
        provider_manifest("sentry", "sentry.io", ProviderCategory::ErrorMonitor),
        sentry_scope,
        sentry_ids,
        true,
    ));
    let registry = Arc::new(
        IntegrationProviderRegistry::builder()
            .register_source(gh.clone())
            .unwrap()
            .register_source(sentry.clone())
            .unwrap()
            .build(),
    );
    let executor = Arc::new(FakeEdgeExecutor::new(vec![gh, sentry]));
    let worker = WritebackOutboxWorker::new(
        fx.store.clone(),
        Arc::clone(&registry),
        Arc::clone(&executor),
        WritebackWorkerConfig::new("writeback-worker-test"),
    );
    (registry, executor, worker)
}

pub(crate) fn test_scope(host: &str, canonical_id: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: canonical_id.to_owned(),
        display_name: canonical_id.to_owned(),
        visibility: ExternalVisibility::Public,
        host: host.to_owned(),
        metadata: BTreeMap::new(),
    }
}

fn map_source_err(err: SourceError) -> EdgeClientError {
    EdgeClientError::EdgeRefused {
        status: 422,
        code: err
            .refusal_code()
            .map_or("SOURCE_ERROR", |c| c.as_str())
            .to_owned(),
        reason_code: err.reason_code(),
        missing_permissions: err.missing_permissions().to_vec(),
        retry_after_at: err.retry_after(),
        message: err.to_string(),
    }
}

fn make_fake_source(
    manifest: IntegrationProviderManifest,
    scope_id: &str,
    ext_ids: &[&str],
    use_bracketed_marker: bool,
) -> FakeIssueSource {
    let host = manifest.host.default_host.clone().unwrap();
    let now = OffsetDateTime::now_utc();
    let mut cfg = FakeSourceConfig {
        use_bracketed_marker,
        ..FakeSourceConfig::default()
    };
    cfg.credentials.insert(
        FAKE_SECRET.to_owned(),
        FakeCredentialBehavior::Valid {
            account: ValidatedAccount {
                account_display: format!("{}-bot", manifest.id),
                host: host.clone(),
                resolved_api_host: None,
                granted_scopes: vec!["issues:write".into()],
                missing_permissions: Vec::new(),
                permission_summary: "Read and write".into(),
                expires_at: None,
            },
        },
    );
    cfg.scopes.push(test_scope(&host, scope_id));
    let records = ext_ids
        .iter()
        .map(|ext_id| make_fake_record(&manifest, &host, scope_id, ext_id, now))
        .collect();
    cfg.items.insert(scope_id.to_owned(), records);
    FakeIssueSource::new(manifest, cfg)
}

fn make_fake_record(
    manifest: &IntegrationProviderManifest,
    host: &str,
    scope_id: &str,
    ext_id: &str,
    now: OffsetDateTime,
) -> FakeItemRecord {
    let open_label = manifest
        .state_label(NormalizedExternalState::Open)
        .to_owned();
    let author = ExternalActor {
        handle: "reporter".into(),
        display_name: None,
        is_bot: false,
    };
    let item = ExternalItem {
        provider_id: manifest.id.clone(),
        host: host.to_owned(),
        external_scope: scope_id.to_owned(),
        external_id: ext_id.to_owned(),
        external_key: format!("{scope_id}#{ext_id}"),
        short_ref: format!("#{ext_id}"),
        url: format!("https://{host}/{scope_id}/issues/{ext_id}"),
        title: format!("Item {ext_id}"),
        body_markdown: "External body".into(),
        normalized_state: NormalizedExternalState::Open,
        state_label: open_label,
        state_reason: None,
        visibility: ExternalVisibility::Public,
        author,
        assignees: vec![],
        labels: vec![],
        milestone: None,
        issue_type: None,
        created_at: now,
        updated_at: now,
        observed_at: now,
        counts: None,
        comments: vec![],
        timeline_refs: vec![],
        attachments: vec![],
        regression_of_resolved: false,
        kind_hint: None,
        priority_hint: None,
        raw_payloads: BTreeMap::new(),
    };
    FakeItemRecord {
        item,
        is_pull_request: false,
        deleted_or_transferred: false,
    }
}

fn provider_manifest(
    id: &str,
    host: &str,
    category: ProviderCategory,
) -> IntegrationProviderManifest {
    let is_code = category == ProviderCategory::CodeHost;
    IntegrationProviderManifest {
        id: id.to_owned(),
        registry_version: REGISTRY_VERSION,
        adapter_version: "1.0.0".to_owned(),
        enabled: true,
        display_name: if is_code { "GitHub" } else { "Sentry" }.to_owned(),
        summary: "Test provider".to_owned(),
        category,
        item_noun: DisplayNoun {
            singular: if is_code { "issue" } else { "error" }.to_owned(),
            plural: if is_code { "issues" } else { "errors" }.to_owned(),
        },
        scope_noun: DisplayNoun {
            singular: "scope".to_owned(),
            plural: "scopes".to_owned(),
        },
        scope_placeholder: "org/project".to_owned(),
        default_triage_name: format!("{id} items"),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some(host.to_owned()),
        },
        host_allowlist_templates: vec![host.to_owned()],
        api_version_pin: ApiVersionPin {
            header_name: None,
            version_value: "v1".to_owned(),
        },
        credential_kinds: vec![CredentialKind::FineGrainedPat],
        capabilities: provider_capabilities(is_code),
        setup_methods: vec![sample_setup_method(host)],
        actions: vec![ProviderActionDescriptor {
            id: "close_on_done".to_owned(),
            label: "Close on Done".to_owned(),
            help: "Closes item when Done.".to_owned(),
            default_enabled: true,
        }],
        state_labels: provider_state_labels(is_code),
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 25,
            supports_etag: false,
            respects_retry_after: true,
            reset_header: None,
        },
    }
}

fn provider_state_labels(is_code: bool) -> BTreeMap<NormalizedExternalState, String> {
    BTreeMap::from([
        (
            NormalizedExternalState::Open,
            if is_code { "Open" } else { "Unresolved" }.to_owned(),
        ),
        (NormalizedExternalState::Closed, "Closed".to_owned()),
        (NormalizedExternalState::Resolved, "Resolved".to_owned()),
        (NormalizedExternalState::Ignored, "Ignored".to_owned()),
        (NormalizedExternalState::Unknown, "Unknown".to_owned()),
    ])
}

fn provider_capabilities(is_code: bool) -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: false,
        comment: true,
        close: is_code,
        close_not_planned: is_code,
        reopen: is_code,
        resolve: !is_code,
        resolve_in_commit: !is_code,
        resolve_in_next_release: !is_code,
        unresolve: !is_code,
        counts: !is_code,
        visibility: true,
        webhook_nudge: false,
        conditional_etag: false,
        cross_source_refs: false,
    }
}

fn sample_setup_method(host: &str) -> SetupMethodDescriptor {
    SetupMethodDescriptor {
        kind: SetupMethodKind::Token,
        label: "Token".to_owned(),
        attribution: "Comments appear as bot.".to_owned(),
        inputs: Vec::new(),
        steps: vec!["Create token.".to_owned()],
        settings_page: Some(SettingsPageTemplate {
            label: "Settings".to_owned(),
            url_template: format!("https://{host}/settings"),
        }),
        permissions: vec![ProviderPermission {
            name: "Issues".to_owned(),
            level: "write".to_owned(),
            reason: "Close issues".to_owned(),
            required: true,
        }],
        expiry_note: None,
    }
}
