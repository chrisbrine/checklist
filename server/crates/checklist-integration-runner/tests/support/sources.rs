//! Deterministic `FakeIssueSource` fixture builders for `CL-747` runner tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use checklist_integration_core::{
    ApiVersionPin, AttachmentDownloadRequest, AttachmentSink, ChangedItemsPage,
    ChangedItemsRequest, CredentialKind, DisplayNoun, DownloadedAttachment, EdgeRequestContext,
    ExternalAction, ExternalActionReceipt, ExternalActor, ExternalItem, ExternalScope,
    ExternalVisibility, FakeCredentialBehavior, FakeIssueSource, FakeItemRecord, FakeSourceConfig,
    HostMode, IntegrationProviderManifest, IntegrationProviderRegistry, IssueSource,
    NormalizedExternalState, ProviderActionDescriptor, ProviderCapabilities, ProviderCategory,
    ProviderHostConfig, REGISTRY_VERSION, RateLimitHints, ResolvedCredential, ScopePage,
    SetupMethodDescriptor, SetupMethodKind, SourceError, SourceFuture, ValidatedAccount,
};
use time::OffsetDateTime;

pub(crate) struct SwappableSource {
    manifest: IntegrationProviderManifest,
    inner: Mutex<Arc<FakeIssueSource>>,
    observed_include_closed: Mutex<Vec<bool>>,
    next_fetch_state: Mutex<Option<NormalizedExternalState>>,
}

impl SwappableSource {
    pub(crate) fn new(config: FakeSourceConfig) -> Arc<Self> {
        let manifest = mock_manifest();
        let inner = Arc::new(FakeIssueSource::new(manifest.clone(), config));
        Arc::new(Self {
            manifest,
            inner: Mutex::new(inner),
            observed_include_closed: Mutex::new(Vec::new()),
            next_fetch_state: Mutex::new(None),
        })
    }

    pub(crate) fn replace(&self, config: FakeSourceConfig) {
        let next = Arc::new(FakeIssueSource::new(self.manifest.clone(), config));
        *self.inner.lock().expect("lock source") = next;
    }

    fn current(&self) -> Arc<FakeIssueSource> {
        Arc::clone(&self.inner.lock().expect("lock source"))
    }

    pub(crate) fn recorded_include_closed(&self) -> Vec<bool> {
        self.observed_include_closed.lock().expect("lock").clone()
    }

    pub(crate) fn change_before_fetch(&self, state: NormalizedExternalState) {
        *self.next_fetch_state.lock().unwrap() = Some(state);
    }

    fn apply_fetch_state(&self, item: &mut ExternalItem) {
        if let Some(state) = self.next_fetch_state.lock().unwrap().take() {
            item.normalized_state = state;
            item.state_label = state.default_label().to_owned();
        }
    }
}

impl IssueSource for SwappableSource {
    fn manifest(&self) -> &IntegrationProviderManifest {
        &self.manifest
    }

    fn validate_credential<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>> {
        let inner = self.current();
        Box::pin(async move { inner.validate_credential(ctx, credential).await })
    }

    fn list_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        let inner = self.current();
        Box::pin(async move {
            inner
                .list_scopes(ctx, credential, query, cursor, limit)
                .await
        })
    }

    fn list_changed_items<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>> {
        self.observed_include_closed
            .lock()
            .expect("lock")
            .push(request.filters.include_closed);
        let inner = self.current();
        Box::pin(async move { inner.list_changed_items(ctx, credential, request).await })
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>> {
        let inner = self.current();
        Box::pin(async move {
            let mut item = inner
                .fetch_item_full(ctx, credential, scope, external_id)
                .await?;
            self.apply_fetch_state(&mut item);
            Ok(item)
        })
    }

    fn download_attachment<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: AttachmentDownloadRequest<'a>,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>> {
        let inner = self.current();
        Box::pin(async move {
            inner
                .download_attachment(ctx, credential, request, sink)
                .await
        })
    }

    fn apply_action<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
        action: &'a ExternalAction,
    ) -> SourceFuture<'a, Result<ExternalActionReceipt, SourceError>> {
        let inner = self.current();
        Box::pin(async move {
            inner
                .apply_action(ctx, credential, scope, external_id, action)
                .await
        })
    }
}

pub(crate) const TEST_PROVIDER: &str = "mockhub";
pub(crate) const TEST_HOST: &str = "mockhub.example.test";

pub(crate) fn mock_manifest() -> IntegrationProviderManifest {
    let nouns = (
        DisplayNoun {
            singular: "issue".into(),
            plural: "issues".into(),
        },
        DisplayNoun {
            singular: "repository".into(),
            plural: "repositories".into(),
        },
    );
    IntegrationProviderManifest {
        id: TEST_PROVIDER.into(),
        registry_version: REGISTRY_VERSION,
        adapter_version: "1.0.0".into(),
        enabled: true,
        display_name: "MockHub".into(),
        summary: "Test tracker".into(),
        category: ProviderCategory::CodeHost,
        item_noun: nouns.0,
        scope_noun: nouns.1,
        scope_placeholder: "org/repo".into(),
        default_triage_name: "MockHub issues".into(),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some(TEST_HOST.into()),
        },
        host_allowlist_templates: vec![TEST_HOST.into()],
        api_version_pin: ApiVersionPin {
            header_name: None,
            version_value: "v1".into(),
        },
        credential_kinds: vec![
            CredentialKind::FineGrainedPat,
            CredentialKind::VaultReference,
        ],
        capabilities: mock_capabilities(),
        setup_methods: mock_setup_methods(),
        actions: mock_actions(),
        state_labels: NormalizedExternalState::ALL
            .into_iter()
            .map(|st| (st, st.default_label().to_owned()))
            .collect(),
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 25,
            supports_etag: true,
            respects_retry_after: true,
            reset_header: None,
        },
    }
}

fn mock_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        comment: true,
        close: true,
        conditional_etag: true,
        ..ProviderCapabilities::default()
    }
}

fn mock_setup_methods() -> Vec<SetupMethodDescriptor> {
    vec![SetupMethodDescriptor {
        kind: SetupMethodKind::Token,
        label: "Token".into(),
        attribution: "Comments appear under test token.".into(),
        inputs: Vec::new(),
        steps: vec!["Enter test token.".into()],
        settings_page: None,
        permissions: Vec::new(),
        expiry_note: None,
    }]
}

fn mock_actions() -> Vec<ProviderActionDescriptor> {
    vec![ProviderActionDescriptor {
        id: "close_on_done".into(),
        label: "Close on Done".into(),
        help: "Closes issue on Done.".into(),
        default_enabled: true,
    }]
}

pub(crate) fn mock_scope(canonical_id: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: canonical_id.into(),
        display_name: canonical_id.into(),
        visibility: ExternalVisibility::Private,
        host: TEST_HOST.into(),
        metadata: BTreeMap::new(),
    }
}

fn reporter_actor() -> ExternalActor {
    ExternalActor {
        is_bot: false,
        display_name: None,
        handle: "reporter".into(),
    }
}

pub(crate) fn mock_item(
    scope: &str,
    external_id: &str,
    state: NormalizedExternalState,
    updated_at: OffsetDateTime,
) -> FakeItemRecord {
    let item = ExternalItem {
        visibility: ExternalVisibility::Private,
        author: reporter_actor(),
        labels: vec!["bug".into()],
        assignees: Vec::new(),
        comments: Vec::new(),
        timeline_refs: Vec::new(),
        attachments: Vec::new(),
        raw_payloads: BTreeMap::new(),
        regression_of_resolved: false,
        counts: None,
        milestone: None,
        issue_type: None,
        kind_hint: None,
        priority_hint: None,
        state_reason: None,
        observed_at: updated_at,
        updated_at,
        created_at: updated_at,
        state_label: state.default_label().into(),
        normalized_state: state,
        body_markdown: format!("Body for {external_id}"),
        title: format!("Issue {external_id} in {scope}"),
        url: format!("https://{TEST_HOST}/{scope}/issues/{external_id}"),
        short_ref: format!("#{external_id}"),
        external_key: format!("{scope}#{external_id}"),
        external_id: external_id.into(),
        external_scope: scope.into(),
        host: TEST_HOST.into(),
        provider_id: TEST_PROVIDER.into(),
    };
    FakeItemRecord {
        item,
        is_pull_request: false,
        deleted_or_transferred: false,
    }
}

pub(crate) fn valid_token_behavior(display: &str) -> FakeCredentialBehavior {
    FakeCredentialBehavior::Valid {
        account: ValidatedAccount {
            account_display: display.into(),
            host: TEST_HOST.into(),
            resolved_api_host: None,
            granted_scopes: vec!["issues:write".into()],
            missing_permissions: Vec::new(),
            permission_summary: "Issues read/write".into(),
            expires_at: None,
        },
    }
}

pub(crate) fn build_registry(config: FakeSourceConfig) -> Arc<IntegrationProviderRegistry> {
    let source = Arc::new(FakeIssueSource::new(mock_manifest(), config));
    Arc::new(
        IntegrationProviderRegistry::builder()
            .register_source(source)
            .expect("register mockhub")
            .build(),
    )
}
