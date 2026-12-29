//! Unified `LinkItemProcessor` composing `CL-748` Draft ticket intake and
//! `CL-750` coalesced per-ticket external activity notes (`docs/external-integrations.md` §§4–6).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use checklist_integration_activity::{
    IntegrationActivityService, NoopSnapshotStore, ProcessTicketActivityRequest,
    SnapshotAttachmentStore, TicketActivityItemInput,
};
use checklist_integration_core::{ExternalItem, IntegrationProviderRegistry, LinkMappingConfig};
use checklist_integration_intake::{
    FetchLinkContext, IntegrationIntakeService, commit_prepared_atomic,
};
use checklist_store_core::Primary;
use checklist_store_integrations::{
    ExternalItemRecord, IntakeOutcome, IntegrationLinkRecord, IntegrationStore,
};
use serde_json::Value;
use time::OffsetDateTime;

use crate::admission::RunnerFuture;
use crate::error::RunnerError;
use crate::health::{build_edge_credential, link_to_scope};
use crate::processor::{ItemProcessOutcome, LinkItemProcessor, RetrievedItemHandoff};

const MAX_PENDING_ACTIVITY_ITEMS: usize = 64;
const MAX_PENDING_ACTIVITY_BYTES: usize = 4 * 1024 * 1024;
const MAX_PENDING_RUNS: usize = 16;

type TicketKey = (String, String);
type TicketBatchEntry = (Vec<TicketActivityItemInput>, usize);
type TicketBatchMap = BTreeMap<TicketKey, TicketBatchEntry>;

#[derive(Default)]
struct PendingRunBatch {
    by_ticket: TicketBatchMap,
    item_count: usize,
    est_bytes: usize,
}

/// Production `LinkItemProcessor` delegating newly retrieved items to
/// `IntegrationIntakeService` (`CL-748`) and batching updates on already-imported
/// items per `(project_id, task_id)` under bounded RAM caps so `IntegrationActivityService`
/// (`CL-750`) posts coalesced activity notes without unbounded in-memory growth.
pub struct CompositeLinkProcessor<S: SnapshotAttachmentStore = NoopSnapshotStore> {
    primary: Arc<Primary>,
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
    intake: IntegrationIntakeService,
    activity: IntegrationActivityService<S>,
    pending_activity: Mutex<BTreeMap<String, PendingRunBatch>>,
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
            let run_id = handoff.run_id;
            let overflow =
                self.buffer_existing_activity(&run_id, handoff.link, record, handoff.item);
            self.flush_ticket_batches(&run_id, overflow).await?;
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
        run_id: &str,
        link: IntegrationLinkRecord,
        record: ExternalItemRecord,
        fetched: ExternalItem,
    ) -> Vec<(TicketKey, Vec<TicketActivityItemInput>)> {
        let Some(task_id) = record.task_id.clone() else {
            return Vec::new();
        };
        let provider_display_name = self
            .registry
            .manifest(&link.provider_id)
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|_| link.provider_id.clone());
        let item_bytes = estimate_item_bytes(&fetched);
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
        if !guard.contains_key(run_id) && guard.len() >= MAX_PENDING_RUNS {
            guard.pop_first();
        }
        let run_batch = guard.entry(run_id.to_owned()).or_default();
        let entry = run_batch.by_ticket.entry(key.clone()).or_default();
        entry.0.push(item);
        entry.1 = entry.1.saturating_add(item_bytes);
        run_batch.item_count += 1;
        run_batch.est_bytes = run_batch.est_bytes.saturating_add(item_bytes);
        drain_overflow_if_needed(run_batch, &key)
    }

    async fn flush_run_activity(&self, run_id: &str) -> Result<(), RunnerError> {
        let batches = {
            let mut guard = self
                .pending_activity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(run_id)
        };
        let Some(batch) = batches else {
            return Ok(());
        };
        let drained = batch
            .by_ticket
            .into_iter()
            .map(|(k, (items, _))| (k, items))
            .collect();
        self.flush_ticket_batches(run_id, drained).await
    }

    async fn flush_ticket_batches(
        &self,
        run_id: &str,
        batches: Vec<(TicketKey, Vec<TicketActivityItemInput>)>,
    ) -> Result<(), RunnerError> {
        for ((project_id, task_id), items) in batches {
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

fn drain_overflow_if_needed(
    run_batch: &mut PendingRunBatch,
    current_key: &TicketKey,
) -> Vec<(TicketKey, Vec<TicketActivityItemInput>)> {
    let over_cap = run_batch.item_count >= MAX_PENDING_ACTIVITY_ITEMS
        || run_batch.est_bytes >= MAX_PENDING_ACTIVITY_BYTES;
    if !over_cap {
        return Vec::new();
    }
    let drain_all = run_batch.by_ticket.len() <= 1;
    let keys_to_drain: Vec<TicketKey> = run_batch
        .by_ticket
        .keys()
        .filter(|k| drain_all || *k != current_key)
        .cloned()
        .collect();
    let mut drained = Vec::with_capacity(keys_to_drain.len());
    for key in keys_to_drain {
        if let Some((items, bytes)) = run_batch.by_ticket.remove(&key) {
            run_batch.item_count = run_batch.item_count.saturating_sub(items.len());
            run_batch.est_bytes = run_batch.est_bytes.saturating_sub(bytes);
            drained.push((key, items));
        }
    }
    drained
}

fn estimate_item_bytes(item: &ExternalItem) -> usize {
    let mut total = item.title.len() + item.body_markdown.len() + 256;
    for comment in &item.comments {
        total = total.saturating_add(comment.body_markdown.len() + 64);
    }
    for value in item.raw_payloads.values() {
        total = total.saturating_add(estimate_json_bytes(value, 0));
    }
    total
}

fn estimate_json_bytes(val: &Value, depth: usize) -> usize {
    if depth >= 16 {
        return 64;
    }
    match val {
        Value::Null | Value::Bool(_) => 8,
        Value::Number(_) => 16,
        Value::String(s) => s.len() + 24,
        Value::Array(arr) => arr.iter().fold(24usize, |acc, v| {
            acc.saturating_add(estimate_json_bytes(v, depth + 1))
        }),
        Value::Object(map) => map.iter().fold(32usize, |acc, (k, v)| {
            acc.saturating_add(k.len())
                .saturating_add(estimate_json_bytes(v, depth + 1))
        }),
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
