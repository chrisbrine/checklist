//! High-level `IntegrationIntakeService` orchestrating off-transaction item preparation
//! and agent external-item operations (`CL-748`, `CL-755`).

use std::sync::Arc;

use checklist_integration_core::{
    ExternalItem, IntegrationProviderManifest, IntegrationProviderRegistry, LinkMappingConfig,
    MappedDraftFields,
};
use checklist_store_core::{Lane, Primary};
use checklist_store_integrations::{AtomicIntakeInput, IntegrationLinkRecord, IntegrationStore};

use crate::assemble::{assemble_draft_brief, compute_item_content_sha256, map_item_for_intake};
use crate::attachments::{
    AttachmentStager, SNAPSHOT_FILENAME, build_inline_snapshot_summary, build_snapshot_json,
    download_and_stage_attachments,
};
use crate::cross_refs::{find_cross_source_matches, load_project_cross_ref_candidates};
use crate::error::IntakeError;
use crate::fetcher::{EdgeItemFetcher, FetchLinkContext};
use crate::types::PreparedIntakeItem;

/// Provider-neutral service that turns newly retrieved external items into Checklist Draft tickets.
#[derive(Clone)]
pub struct IntegrationIntakeService {
    pub(crate) primary: Arc<Primary>,
    pub(crate) store: IntegrationStore,
    pub(crate) registry: Arc<IntegrationProviderRegistry>,
    pub(crate) fetcher: Arc<dyn EdgeItemFetcher>,
    stager: Arc<dyn AttachmentStager>,
}

impl IntegrationIntakeService {
    /// Construct an intake service sharing an existing verified-primary integration pool.
    pub fn new(
        primary: Arc<Primary>,
        registry: Arc<IntegrationProviderRegistry>,
        fetcher: Arc<dyn EdgeItemFetcher>,
        stager: Arc<dyn AttachmentStager>,
    ) -> Self {
        let store = IntegrationStore::new(Arc::clone(&primary));
        Self {
            primary,
            store,
            registry,
            fetcher,
            stager,
        }
    }

    /// Derive a dedicated bounded 4-connection `integration_pool` from `primary` (§2.2).
    pub fn from_primary(
        primary: &Primary,
        registry: Arc<IntegrationProviderRegistry>,
        fetcher: Arc<dyn EdgeItemFetcher>,
        stager: Arc<dyn AttachmentStager>,
    ) -> Self {
        let pool = checklist_store_core::postgres::integration_pool_from(primary.pool());
        let dedicated = Arc::new(Primary::for_verified_primary(pool, primary.identity()));
        Self::new(dedicated, registry, fetcher, stager)
    }

    /// Access the underlying `IntegrationStore`.
    pub fn store(&self) -> &IntegrationStore {
        &self.store
    }

    /// Prepare one fetched `ExternalItem` outside any PostgreSQL write lock: cross-source
    /// reference scan, bounded attachment downloads, `external-snapshot.json` staging, and Draft
    /// brief/field assembly.
    pub async fn prepare_item(
        &self,
        link: &IntegrationLinkRecord,
        manifest: &IntegrationProviderManifest,
        ctx: FetchLinkContext<'_>,
        item: &ExternalItem,
        mapping_config: &LinkMappingConfig,
    ) -> Result<PreparedIntakeItem, IntakeError> {
        let candidates = self.load_cross_refs(&link.project_id).await?;
        let cross_refs = find_cross_source_matches(item, &candidates);
        let citations: Vec<String> = cross_refs.iter().map(|m| m.citation.clone()).collect();
        let related_task_ids: Vec<String> = cross_refs.into_iter().map(|m| m.task_id).collect();
        let (mut staged, skipped) = download_and_stage_attachments(
            self.fetcher.as_ref(),
            self.stager.as_ref(),
            manifest,
            ctx,
            &link.project_id,
            item,
        )
        .await;
        let snapshot_bytes = build_snapshot_json(item, &skipped)?;
        let mut snapshot = self
            .stager
            .stage_generated_bytes(
                &link.project_id,
                SNAPSHOT_FILENAME,
                "application/json",
                snapshot_bytes,
            )
            .await?;
        snapshot.inline_snapshot_summary = Some(build_inline_snapshot_summary(item));
        let snapshot_id = snapshot.attachment_id.clone();
        staged.insert(0, snapshot);
        let mapped = map_item_for_intake(&self.registry, item, mapping_config);
        let brief = assemble_draft_brief(item, manifest, &citations, &skipped);
        let extra_tag_names = mapped.tags.clone();
        let atomic_input = self.build_atomic_input(
            link,
            &manifest.default_triage_name,
            item,
            mapped,
            (brief, related_task_ids, snapshot_id),
        );
        Ok(PreparedIntakeItem {
            project_id: link.project_id.clone(),
            provider_id: link.provider_id.clone(),
            atomic_input,
            extra_tag_names,
            staged_attachments: staged,
            skipped_attachments: skipped,
        })
    }

    fn build_atomic_input(
        &self,
        link: &IntegrationLinkRecord,
        default_triage_name: &str,
        item: &ExternalItem,
        mapped: MappedDraftFields,
        assembled: (String, Vec<String>, String),
    ) -> AtomicIntakeInput {
        let (brief, related_task_ids, snapshot_id) = assembled;
        let digest = compute_item_content_sha256(item);
        AtomicIntakeInput {
            store_incarnation: self.primary.identity().incarnation,
            link_id: link.id.clone(),
            default_triage_name: default_triage_name.to_owned(),
            regression_of_resolved: item.regression_of_resolved,
            snapshot_attachment_id: Some(snapshot_id),
            content_sha256: digest,
            observed_at: item.observed_at,
            last_external_updated_at: Some(item.updated_at),
            counts: item.counts.clone(),
            visibility: item.visibility,
            state_label: item.state_label.clone(),
            normalized_state: item.normalized_state,
            related_task_ids,
            extra_tag_ids: Vec::new(),
            starter_fields: mapped.starter_fields,
            priority: mapped.priority,
            kind: mapped.kind,
            brief,
            title: mapped.title,
            url: item.url.clone(),
            short_ref: item.short_ref.clone(),
            external_key: item.external_key.clone(),
            external_id: item.external_id.clone(),
        }
    }

    async fn load_cross_refs(
        &self,
        project_id: &str,
    ) -> Result<Vec<crate::cross_refs::CrossRefCandidate>, IntakeError> {
        let (mut tx, _) = self.primary.begin(Lane::Read).await?;
        let rows = load_project_cross_ref_candidates(&mut tx, project_id).await?;
        tx.commit().await?;
        Ok(rows)
    }
}
