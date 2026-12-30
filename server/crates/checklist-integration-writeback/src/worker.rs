//! Durable write-back outbox delivery worker (`CL-749`, §6.1).
//!
//! Leases due `pending` rows via `checklist-store-integrations`, executes `apply_action`
//! through `checklist-integration-edge` strictly outside any PostgreSQL transaction,
//! retries transient failures with capped backoff, and records terminal receipts & health.

mod classify;
mod executor;
mod outcome;
mod precheck;

use std::sync::Arc;

use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::metrics::{IntegrationWorkKind, set_integration_queue_depth};
use checklist_store_integrations::{
    ActionContextBatch, IntegrationActionRecord, IntegrationStore, IntegrationStoreError,
};
use uuid::Uuid;

use crate::error::WritebackError;
use executor::build_edge_request;
pub use executor::{EdgeActionExecutor, EdgeActionRequest, EdgeBridgeExecutor, ExecutorFuture};
use outcome::{handle_edge_error, handle_receipt, record_terminal_receipt};
use precheck::{LoadedContext, PrecheckDecision, precheck_action};

const DEFAULT_LEASE_SECONDS: i64 = 120;
const DEFAULT_BATCH_LIMIT: i64 = 5;

/// Runtime settings for one `WritebackOutboxWorker` instance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WritebackWorkerConfig {
    pub lease_owner: String,
    pub lease_seconds: i64,
    batch_limit: i64,
}

impl WritebackWorkerConfig {
    pub fn new(lease_owner: impl Into<String>) -> Self {
        Self {
            lease_owner: lease_owner.into(),
            lease_seconds: DEFAULT_LEASE_SECONDS,
            batch_limit: DEFAULT_BATCH_LIMIT,
        }
    }
}

/// Counts observed during a single `WritebackOutboxWorker::drain_once` pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WritebackDrainSummary {
    pub leased: usize,
    pub applied: usize,
    pub skipped: usize,
    pub retried: usize,
    pub failed: usize,
    pub errors: usize,
}

/// Outbox delivery worker dispatching leased write-back actions to `checklist-integration-edge`.
pub struct WritebackOutboxWorker<E: EdgeActionExecutor> {
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
    executor: Arc<E>,
    config: WritebackWorkerConfig,
}

impl<E: EdgeActionExecutor> WritebackOutboxWorker<E> {
    pub fn new(
        store: IntegrationStore,
        registry: Arc<IntegrationProviderRegistry>,
        executor: Arc<E>,
        config: WritebackWorkerConfig,
    ) -> Self {
        Self {
            store,
            registry,
            executor,
            config,
        }
    }

    /// Lease one batch of due pending actions and deliver each outside any DB transaction,
    /// isolating per-action errors so one failing row never strands the rest of the batch.
    pub async fn drain_once(&self) -> Result<WritebackDrainSummary, WritebackError> {
        let attempt_owner = derive_attempt_lease_owner(&self.config.lease_owner);
        let leased = self
            .store
            .lease_due_actions(
                &attempt_owner,
                self.config.lease_seconds,
                self.config.batch_limit,
            )
            .await?;
        let mut summary = WritebackDrainSummary {
            leased: leased.len(),
            ..WritebackDrainSummary::default()
        };
        set_integration_queue_depth(
            IntegrationWorkKind::Writeback,
            i64::try_from(leased.len()).unwrap_or(i64::MAX),
        );
        if leased.is_empty() {
            return Ok(summary);
        }
        let batch_ctx = self.store.load_action_contexts(&leased).await?;
        for idx in 0..leased.len() {
            self.process_leased_isolated(&attempt_owner, &leased[idx..], &batch_ctx, &mut summary)
                .await?;
            let remaining = leased.len().saturating_sub(idx + 1);
            set_integration_queue_depth(
                IntegrationWorkKind::Writeback,
                i64::try_from(remaining).unwrap_or(i64::MAX),
            );
        }
        Ok(summary)
    }

    async fn process_leased_isolated(
        &self,
        lease_owner: &str,
        remaining: &[IntegrationActionRecord],
        batch_ctx: &ActionContextBatch,
        summary: &mut WritebackDrainSummary,
    ) -> Result<(), WritebackError> {
        let Err(err) = self
            .process_leased(lease_owner, remaining, batch_ctx, summary)
            .await
        else {
            return Ok(());
        };
        summary.errors += 1;
        if is_fatal_store_error(&err) {
            return Err(err);
        }
        Ok(())
    }

    async fn process_leased(
        &self,
        lease_owner: &str,
        remaining: &[IntegrationActionRecord],
        batch_ctx: &ActionContextBatch,
        summary: &mut WritebackDrainSummary,
    ) -> Result<(), WritebackError> {
        let action = &remaining[0];
        let ctx = resolve_action_context(action, batch_ctx)?;
        match precheck_action(&self.registry, action, &ctx) {
            PrecheckDecision::SkipSilent => return Ok(()),
            PrecheckDecision::RecordReceipt(early_receipt) => {
                return record_terminal_receipt(
                    &self.store,
                    lease_owner,
                    action,
                    &early_receipt,
                    summary,
                )
                .await;
            }
            PrecheckDecision::Execute => {}
        }
        if !self.verify_and_renew_batch(remaining, lease_owner).await? {
            summary.errors += 1;
            return Ok(());
        }
        let item = ctx
            .item
            .as_ref()
            .ok_or(WritebackError::InvalidTransition("missing external item"))?;
        let cred = ctx
            .credential
            .ok_or(WritebackError::InvalidTransition("missing credential"))?;
        let request = build_edge_request(action, &ctx.link, &ctx.connection, cred, item);
        // Edge I/O runs strictly outside any PostgreSQL transaction (§3.3 #2, §6.1).
        match self.executor.apply_action(request).await {
            Ok(receipt) => {
                handle_receipt(
                    &self.store,
                    &self.registry,
                    lease_owner,
                    (action, item, &receipt),
                    summary,
                )
                .await
            }
            Err(err) => {
                handle_edge_error(&self.store, lease_owner, (action, item, &err), summary).await
            }
        }
    }

    async fn verify_and_renew_batch(
        &self,
        remaining: &[IntegrationActionRecord],
        lease_owner: &str,
    ) -> Result<bool, WritebackError> {
        let ids: Vec<String> = remaining.iter().map(|a| a.id.clone()).collect();
        let renewed = self
            .store
            .renew_action_leases(&ids, lease_owner, self.config.lease_seconds)
            .await?;
        Ok(renewed.iter().any(|id| id == &remaining[0].id))
    }
}

fn derive_attempt_lease_owner(prefix: &str) -> String {
    let suffix = Uuid::new_v4();
    let max_prefix = 256 - 37;
    let trimmed = prefix.trim();
    let base = if trimmed.is_empty() {
        "writeback"
    } else if trimmed.len() > max_prefix {
        &trimmed[..trimmed.floor_char_boundary(max_prefix)]
    } else {
        trimmed
    };
    format!("{base}:{suffix}")
}

fn resolve_action_context(
    action: &IntegrationActionRecord,
    batch: &ActionContextBatch,
) -> Result<LoadedContext, WritebackError> {
    let link = batch
        .links
        .get(&action.link_id)
        .cloned()
        .ok_or(WritebackError::Store(IntegrationStoreError::NotFound))?;
    let (connection, credential) = batch
        .connections
        .get(&action.connection_id)
        .cloned()
        .ok_or(WritebackError::Store(IntegrationStoreError::NotFound))?;
    let item = batch
        .items
        .get(&action.external_item_id)
        .filter(|i| {
            i.project_id == action.project_id
                && i.task_id.as_deref() == Some(action.task_id.as_str())
        })
        .cloned();
    Ok(LoadedContext {
        link,
        connection,
        credential,
        item,
    })
}

fn is_fatal_store_error(err: &WritebackError) -> bool {
    matches!(
        err,
        WritebackError::Store(IntegrationStoreError::Store(store_err))
            if matches!(
                store_err.code(),
                "STORE_UNAVAILABLE" | "FENCED" | "READ_ONLY"
            )
    )
}
