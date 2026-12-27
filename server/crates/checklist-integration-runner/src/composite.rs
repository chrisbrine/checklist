//! Unified `LinkItemProcessor` composing `CL-748` Draft ticket intake and
//! `CL-750` coalesced per-ticket external activity notes (`docs/external-integrations.md` §§4–6).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use checklist_integration_activity::{
    IntegrationActivityService, NoopSnapshotStore, ProcessTicketActivityRequest,
    SnapshotAttachmentStore, TicketActivityItemInput,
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

type TicketBatchMap = BTreeMap<(String, String), Vec<TicketActivityItemInput>>;

/// Production `LinkItemProcessor` delegating newly retrieved items to
/// `IntegrationIntakeService` (`CL-748`) and batching updates on already-imported
/// items per `(project_id, task_id)` so `IntegrationActivityService` (`CL-750`)
/// posts at most ONE coalesced activity note per open ticket per check run.
pub struct CompositeLinkProcessor<S: SnapshotAttachmentStore = NoopSnapshotStore> {
    primary: Arc<Primary>,
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
    intake: IntegrationIntakeService,
    activity: IntegrationActivityService<S>,
    pending_activity: Mutex<BTreeMap<String, TicketBatchMap>>,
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
            pending_activity: Mutex::new(BTreeMap::new()),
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
            self.buffer_existing_activity(handoff.run_id, handoff.link, record, handoff.item);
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

    fn buffer_existing_activity(
        &self,
        run_id: String,
        link: IntegrationLinkRecord,
        record: ExternalItemRecord,
        fetched: checklist_integration_core::ExternalItem,
    ) {
        let Some(task_id) = record.task_id.clone() else {
            return;
        };
        let provider_display_name = self
            .registry
            .manifest(&link.provider_id)
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|_| link.provider_id.clone());
        let key = (record.project_id.clone(), task_id);
        let item = TicketActivityItemInput {
            provider_display_name,
            link,
            record,
            fetched,
            prior_snapshot: None,
        };
        let mut guard = self
            .pending_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(run_id)
            .or_default()
            .entry(key)
            .or_default()
            .push(item);
    }

    async fn flush_run_activity(&self, run_id: &str) -> Result<(), RunnerError> {
        let batches = {
            let mut guard = self
                .pending_activity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(run_id)
        };
        let Some(by_ticket) = batches else {
            return Ok(());
        };
        for ((project_id, task_id), items) in by_ticket {
            let request = ProcessTicketActivityRequest {
                project_id,
                task_id,
                check_run_id: Some(run_id.to_owned()),
                items,
            };
            self.activity
                .process_ticket_items(request)
                .await
                .map_err(map_activity_err)?;
        }
        Ok(())
    }

    fn clear_run_activity(&self, run_id: &str) {
        let mut guard = self
            .pending_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(run_id);
    }
}

impl<S: SnapshotAttachmentStore + 'static> LinkItemProcessor for CompositeLinkProcessor<S> {
    fn handle_item<'a>(
        &'a self,
        handoff: RetrievedItemHandoff,
    ) -> RunnerFuture<'a, Result<ItemProcessOutcome, RunnerError>> {
        Box::pin(self.process_handoff(handoff))
    }

    fn finish_run<'a>(&'a self, run_id: &'a str) -> RunnerFuture<'a, Result<(), RunnerError>> {
        Box::pin(self.flush_run_activity(run_id))
    }

    fn discard_run(&self, run_id: &str) {
        self.clear_run_activity(run_id);
    }
}

fn map_activity_err(err: checklist_integration_activity::ActivityError) -> RunnerError {
    RunnerError::Aborted(format!("activity processing failed: {err}"))
}

const fn map_intake_outcome(outcome: &IntakeOutcome) -> ItemProcessOutcome {
    match outcome {
        IntakeOutcome::Created { .. } => ItemProcessOutcome::New,
        IntakeOutcome::AlreadyImported(_)
        | IntakeOutcome::BlockedTombstone(_)
        | IntakeOutcome::AlreadySkipped(_) => ItemProcessOutcome::Skipped,
    }
}
