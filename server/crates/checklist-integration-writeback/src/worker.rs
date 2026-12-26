//! Durable write-back outbox delivery worker (`CL-749`, §6.1).
//!
//! Leases due `pending` rows via `checklist-store-integrations`, executes `apply_action`
//! through `checklist-integration-edge` strictly outside any PostgreSQL transaction,
//! retries transient failures with capped backoff, and records terminal receipts & health.

mod classify;
mod executor;
mod outcome;

use std::sync::Arc;

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
    IntegrationProviderRegistry, IntegrationReasonCode,
};
use checklist_store_integrations::{
    ConnectionRecord, ConnectionState, CredentialStorage, ExternalItemDisposition,
    ExternalItemRecord, IntegrationActionRecord, IntegrationLinkRecord, IntegrationStore,
};
use time::OffsetDateTime;

use crate::error::WritebackError;
use executor::build_edge_request;
pub use executor::{EdgeActionExecutor, EdgeActionRequest, EdgeBridgeExecutor, ExecutorFuture};
use outcome::{handle_edge_error, handle_receipt, record_terminal_receipt};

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
            lease_seconds: 60,
            batch_limit: 25,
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
}

/// Outbox delivery worker dispatching leased write-back actions to `checklist-integration-edge`.
pub struct WritebackOutboxWorker<E: EdgeActionExecutor> {
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
    executor: Arc<E>,
    config: WritebackWorkerConfig,
}

struct LoadedContext {
    link: IntegrationLinkRecord,
    connection: ConnectionRecord,
    credential: Option<CredentialStorage>,
    item: Option<ExternalItemRecord>,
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

    /// Lease one batch of due pending actions and deliver each outside any DB transaction.
    pub async fn drain_once(&self) -> Result<WritebackDrainSummary, WritebackError> {
        let leased = self
            .store
            .lease_due_actions(
                &self.config.lease_owner,
                self.config.lease_seconds,
                self.config.batch_limit,
            )
            .await?;
        let mut summary = WritebackDrainSummary {
            leased: leased.len(),
            ..WritebackDrainSummary::default()
        };
        for action in leased {
            self.process_leased(&action, &mut summary).await?;
        }
        Ok(summary)
    }

    async fn process_leased(
        &self,
        action: &IntegrationActionRecord,
        summary: &mut WritebackDrainSummary,
    ) -> Result<(), WritebackError> {
        let ctx = self.load_action_context(action).await?;
        if let Some(early_receipt) = self.precheck_skip_or_fail(action, &ctx) {
            record_terminal_receipt(
                &self.store,
                &self.config.lease_owner,
                action,
                &early_receipt,
                summary,
            )
            .await?;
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
                    &self.config.lease_owner,
                    (action, item, &receipt),
                    summary,
                )
                .await
            }
            Err(err) => {
                handle_edge_error(
                    &self.store,
                    &self.config.lease_owner,
                    (action, item, &err),
                    summary,
                )
                .await
            }
        }
    }

    async fn load_action_context(
        &self,
        action: &IntegrationActionRecord,
    ) -> Result<LoadedContext, WritebackError> {
        let link = self.store.get_link(&action.link_id).await?;
        let connection = self.store.get_connection(&action.connection_id).await?;
        let credential = self
            .store
            .load_connection_credential(&action.connection_id)
            .await?;
        let items = self
            .store
            .list_ticket_external_items(&action.project_id, &action.task_id)
            .await?;
        let item = items
            .into_iter()
            .find(|candidate| candidate.id == action.external_item_id);
        Ok(LoadedContext {
            link,
            connection,
            credential,
            item,
        })
    }

    fn precheck_skip_or_fail(
        &self,
        action: &IntegrationActionRecord,
        ctx: &LoadedContext,
    ) -> Option<ExternalActionReceipt> {
        let now = OffsetDateTime::now_utc();
        let Some(item) = &ctx.item else {
            return Some(skipped_receipt(
                now,
                ActionAppliedVia::ItemGone,
                "Skipped: linked external item is no longer attached to this ticket.",
            ));
        };
        if !matches!(
            item.disposition,
            ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
        ) {
            return Some(skipped_receipt(
                now,
                ActionAppliedVia::ItemGone,
                "Skipped: external item is unlinked or purged.",
            ));
        }
        if matches!(
            action.action_kind,
            ExternalActionKind::Reopen | ExternalActionKind::Unresolve
        ) && item.checklist_closed_by_action_id.is_none()
        {
            return Some(skipped_receipt(
                now,
                ActionAppliedVia::AlreadyInState,
                "Skipped reopen: Checklist did not close or resolve this external item.",
            ));
        }
        if self
            .registry
            .require_enabled(&ctx.link.provider_id)
            .is_err()
        {
            return Some(skipped_receipt(
                now,
                ActionAppliedVia::AlreadyInState,
                "Skipped: integration provider is disabled.",
            ));
        }
        if ctx.connection.state != ConnectionState::Active || ctx.credential.is_none() {
            return Some(ExternalActionReceipt {
                state: ActionReceiptState::Failed,
                applied_via: None,
                text: "Connection credential is unavailable or revoked.".to_owned(),
                at: now,
                external_action_id: None,
                reason_code: Some(IntegrationReasonCode::CredentialRejected),
            });
        }
        None
    }
}

fn skipped_receipt(at: OffsetDateTime, via: ActionAppliedVia, text: &str) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Skipped,
        applied_via: Some(via),
        text: text.to_owned(),
        at,
        external_action_id: None,
        reason_code: None,
    }
}
