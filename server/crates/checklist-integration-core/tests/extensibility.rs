//! Extensibility proof: adding a fourth synthetic provider (`example_tracker`)
//! requires ONLY an `IssueSource` adapter + one registry entry, with ZERO changes to core types (§1.1, §1.6 #8).

mod support;

use std::sync::Arc;

use checklist_integration_core::{
    ActionReceiptState, AttachmentDownloadRequest, AttachmentSink, ChangedItemsPage,
    ChangedItemsRequest, DownloadedAttachment, EdgeRequestContext, ExternalAction,
    ExternalActionReceipt, ExternalItem, ExternalItemLastReceipt, ExternalItemRef,
    ExternalItemRefContext, ExternalItemRelation, ExternalScope, FakeIssueSource,
    IntegrationProviderManifest, IntegrationProviderRegistry, IssueSource, LinkMappingConfig,
    MappedDraftFields, NormalizedExternalState, ProjectedExternalState, ProviderCategory,
    ResolvedCredential, ScopePage, SourceError, SourceFuture, TicketKind, TicketPriority,
    ValidatedAccount, WebhookHeaders, WebhookNudge, conformance::ConformanceSuite,
    default_map_item_to_draft,
};

/// Synthetic fourth tracker adapter wrapping core traits with a provider-specific mapping override.
struct ExampleTrackerAdapter {
    inner: FakeIssueSource,
}

impl IssueSource for ExampleTrackerAdapter {
    fn manifest(&self) -> &IntegrationProviderManifest {
        self.inner.manifest()
    }

    fn validate_credential<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>> {
        self.inner.validate_credential(ctx, credential)
    }

    fn list_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        self.inner
            .list_scopes(ctx, credential, query, cursor, limit)
    }

    fn list_changed_items<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>> {
        self.inner.list_changed_items(ctx, credential, request)
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>> {
        self.inner
            .fetch_item_full(ctx, credential, scope, external_id)
    }

    fn download_attachment<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: AttachmentDownloadRequest<'a>,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>> {
        self.inner
            .download_attachment(ctx, credential, request, sink)
    }

    fn apply_action<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
        action: &'a ExternalAction,
    ) -> SourceFuture<'a, Result<ExternalActionReceipt, SourceError>> {
        self.inner
            .apply_action(ctx, credential, scope, external_id, action)
    }

    fn parse_webhook_nudge(
        &self,
        headers: &WebhookHeaders,
        body: &[u8],
        secret: &[u8],
    ) -> Result<WebhookNudge, SourceError> {
        self.inner.parse_webhook_nudge(headers, body, secret)
    }

    fn map_item_to_draft(
        &self,
        item: &ExternalItem,
        link: &LinkMappingConfig,
    ) -> MappedDraftFields {
        let mut draft = default_map_item_to_draft(item, link);
        if item.labels.iter().any(|l| l.eq_ignore_ascii_case("bug")) {
            draft.kind = TicketKind::Bug;
            draft.priority = TicketPriority::Urgent;
        }
        draft
    }
}

#[tokio::test]
async fn synthetic_fourth_provider_registers_and_passes_conformance_without_core_edits() {
    let (fake, scenario) = support::build_fake_and_scenario(
        "example_tracker",
        "tracker.example.test",
        ProviderCategory::IssueTracker,
    );
    let adapter: Arc<dyn IssueSource> = Arc::new(ExampleTrackerAdapter { inner: fake });

    let existing = support::sample_manifest("github", "api.github.com", ProviderCategory::CodeHost);
    let registry = IntegrationProviderRegistry::builder()
        .register_manifest(existing)
        .expect("register existing manifest")
        .register_source(Arc::clone(&adapter))
        .expect("register synthetic fourth provider")
        .build();

    assert_eq!(registry.manifests().len(), 2);
    let resolved = registry
        .operational_source("example_tracker")
        .expect("resolve synthetic provider");

    let report = ConformanceSuite::new(Arc::clone(&resolved))
        .run(&scenario)
        .await
        .expect("example_tracker passes full conformance suite");
    assert_eq!(report.provider_id, "example_tracker");
    assert_eq!(report.passed_checks.len(), 9);

    let item = resolved
        .fetch_item_full(
            &scenario.ctx,
            &scenario.valid_credential,
            &scenario.primary_scope,
            &scenario.full_item_id,
        )
        .await
        .expect("fetch full item");
    let mapped = resolved.map_item_to_draft(&item, &LinkMappingConfig::default());
    assert_eq!(mapped.kind, TicketKind::Bug);
    assert_eq!(mapped.priority, TicketPriority::Urgent);
    assert!(mapped.tags.contains(&"source:example_tracker".to_owned()));

    verify_example_tracker_projection(resolved.manifest(), &item, scenario.ctx.observed_at);
}

fn verify_example_tracker_projection(
    manifest: &IntegrationProviderManifest,
    item: &ExternalItem,
    at: time::OffsetDateTime,
) {
    let mut ignored = item.clone();
    ignored.normalized_state = NormalizedExternalState::Ignored;
    ignored.state_label = "Muted".to_owned();
    let reference = ExternalItemRef::from_item(
        &ignored,
        manifest,
        ExternalItemRefContext {
            relation: ExternalItemRelation::Imported,
            planned: None,
            last_receipt: Some(ExternalItemLastReceipt {
                state: ActionReceiptState::Applied,
                text: "Resolved.".to_owned(),
                at,
                reason_code: None,
            }),
            latest_activity_summary: None,
        },
    );
    assert_eq!(reference.provider_id, "example_tracker");
    assert_eq!(reference.provider_name, "Provider example_tracker");
    assert_eq!(reference.category, ProviderCategory::IssueTracker);
    assert_eq!(reference.normalized_state, ProjectedExternalState::Closed);
    assert_eq!(reference.state_label, "Muted");
}
