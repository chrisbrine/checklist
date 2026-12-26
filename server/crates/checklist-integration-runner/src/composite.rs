//! Unified `LinkItemProcessor` composing `CL-748` Draft ticket intake and
//! `CL-750` external activity notes (`docs/external-integrations.md` §§4–6).

use std::sync::Arc;

use checklist_integration_activity::{
    IntegrationActivityService, NoopSnapshotStore, ProcessItemActivityRequest,
    SnapshotAttachmentStore,
};
use checklist_integration_core::{IntegrationProviderRegistry, LinkMappingConfig};
use checklist_integration_intake::{
    FetchLinkContext, IntegrationIntakeService, commit_prepared_atomic,
};
use checklist_store_core::Primary;
use checklist_store_integrations::{
    ExternalItemRecord, IntakeOutcome, IntegrationLinkRecord, IntegrationStore,
};
use time::OffsetDateTime;

use crate::admission::RunnerFuture;
use crate::error::RunnerError;
use crate::health::{build_edge_credential, link_to_scope};
use crate::processor::{ItemProcessOutcome, LinkItemProcessor, RetrievedItemHandoff};

/// Production `LinkItemProcessor` delegating newly retrieved items to
/// `IntegrationIntakeService` (`CL-748`) and updates on already-imported items
/// to `IntegrationActivityService` (`CL-750`).
pub struct CompositeLinkProcessor<S: SnapshotAttachmentStore = NoopSnapshotStore> {
    primary: Arc<Primary>,
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
    intake: IntegrationIntakeService,
    activity: IntegrationActivityService<S>,
}

impl<S: SnapshotAttachmentStore> CompositeLinkProcessor<S> {
    /// Construct a composite processor backed by the intake and activity services.
    pub fn new(
        primary: Arc<Primary>,
        store: IntegrationStore,
        registry: Arc<IntegrationProviderRegistry>,
        intake: IntegrationIntakeService,
        activity: IntegrationActivityService<S>,
    ) -> Self {
        Self {
            primary,
            store,
            registry,
            intake,
            activity,
        }
    }

    async fn process_handoff(
        &self,
        handoff: RetrievedItemHandoff,
    ) -> Result<ItemProcessOutcome, RunnerError> {
        if handoff.is_new_candidate {
            return self.handle_new_intake(handoff).await;
        }
        if let Some(record) = handoff.existing {
            self.handle_existing_activity(handoff.run_id, handoff.link, record, handoff.item)
                .await?;
        }
        Ok(ItemProcessOutcome::Skipped)
    }

    async fn handle_new_intake(
        &self,
        handoff: RetrievedItemHandoff,
    ) -> Result<ItemProcessOutcome, RunnerError> {
        let manifest = self
            .registry
            .require_enabled(&handoff.link.provider_id)
            .map_err(|code| RunnerError::Aborted(format!("provider unavailable: {code}")))?;
        let conn = self
            .store
            .get_connection(&handoff.link.connection_id)
            .await?;
        let storage = self
            .store
            .load_connection_credential(&conn.id)
            .await?
            .ok_or_else(|| RunnerError::Aborted("missing stored connection credential".into()))?;
        let credential = build_edge_credential(&conn, storage);
        let scope = link_to_scope(&handoff.link);
        let correlation = format!("run-{}-intake-{}", handoff.run_id, handoff.item.external_id);
        let ctx = FetchLinkContext {
            provider_id: &handoff.link.provider_id,
            scope: &scope,
            credential: &credential,
            correlation_id: &correlation,
            observed_at: OffsetDateTime::now_utc(),
        };
        let prepared = self
            .intake
            .prepare_item(
                &handoff.link,
                manifest,
                ctx,
                &handoff.item,
                &LinkMappingConfig::default(),
            )
            .await
            .map_err(|err| RunnerError::Aborted(format!("intake prepare failed: {err}")))?;
        let (outcome, _) = commit_prepared_atomic(&self.primary, &prepared)
            .await
            .map_err(|err| RunnerError::Aborted(format!("intake commit failed: {err}")))?;
        Ok(map_intake_outcome(&outcome))
    }

    async fn handle_existing_activity(
        &self,
        run_id: String,
        link: IntegrationLinkRecord,
        record: ExternalItemRecord,
        fetched: checklist_integration_core::ExternalItem,
    ) -> Result<(), RunnerError> {
        let provider_display_name = self
            .registry
            .manifest(&link.provider_id)
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|_| link.provider_id.clone());
        let request = ProcessItemActivityRequest {
            provider_display_name,
            check_run_id: Some(run_id),
            link,
            record,
            fetched,
            prior_snapshot: None,
        };
        self.activity
            .process_item(request)
            .await
            .map_err(|err| RunnerError::Aborted(format!("activity processing failed: {err}")))?;
        Ok(())
    }
}

impl<S: SnapshotAttachmentStore + 'static> LinkItemProcessor for CompositeLinkProcessor<S> {
    fn handle_item<'a>(
        &'a self,
        handoff: RetrievedItemHandoff,
    ) -> RunnerFuture<'a, Result<ItemProcessOutcome, RunnerError>> {
        Box::pin(self.process_handoff(handoff))
    }
}

const fn map_intake_outcome(outcome: &IntakeOutcome) -> ItemProcessOutcome {
    match outcome {
        IntakeOutcome::Created { .. } => ItemProcessOutcome::New,
        IntakeOutcome::AlreadyImported(_)
        | IntakeOutcome::BlockedTombstone(_)
        | IntakeOutcome::AlreadySkipped(_) => ItemProcessOutcome::Skipped,
    }
}
