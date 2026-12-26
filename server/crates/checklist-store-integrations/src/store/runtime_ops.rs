//! Pooled verified-primary outbox action, check run, settings, and restore methods on `IntegrationStore`.

use checklist_integration_core::{ExternalActionReceipt, IntegrationReasonCode};
use checklist_store_core::Lane;

use crate::actions::{self, EnqueueActionInput};
use crate::error::IntegrationStoreError;
use crate::restore::{self, IncarnationReconcileOutcome, RestorePauseOutcome};
use crate::runs::{self, StartCheckRunInput, StartCheckRunOutcome};
use crate::store::{IntegrationStore, tx_op};
use crate::types::{
    CheckRunCounts, CheckRunLinkResult, CheckRunObserverRecord, CheckRunRecord, CheckRunScopeKind,
    CheckRunWaitReason, InstallationIntegrationSettings, IntegrationActionRecord,
    IntegrationLinkRecord,
};

impl IntegrationStore {
    pub async fn enqueue_action(
        &self,
        input: &EnqueueActionInput,
    ) -> Result<IntegrationActionRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => actions::enqueue_action(&mut tx, input))
    }

    pub async fn lease_due_actions(
        &self,
        lease_owner: &str,
        lease_seconds: i64,
        limit: i64,
    ) -> Result<Vec<IntegrationActionRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => actions::lease_due_actions(&mut tx, lease_owner, lease_seconds, limit))
    }

    pub async fn record_action_retry(
        &self,
        action_id: &str,
        lease_owner: &str,
        error_code: IntegrationReasonCode,
        retry_after_secs: Option<i64>,
    ) -> Result<IntegrationActionRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => {
            actions::record_action_retry(&mut tx, action_id, lease_owner, error_code, retry_after_secs)
        })
    }

    pub async fn record_action_receipt(
        &self,
        action_id: &str,
        lease_owner: &str,
        receipt: &ExternalActionReceipt,
    ) -> Result<IntegrationActionRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => actions::record_action_receipt(&mut tx, action_id, lease_owner, receipt))
    }

    pub async fn list_ticket_actions(
        &self,
        project_id: &str,
        task_id: &str,
        limit: i64,
    ) -> Result<Vec<IntegrationActionRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => actions::list_ticket_actions(&mut tx, project_id, task_id, limit))
    }

    pub async fn start_or_join_check_run(
        &self,
        input: &StartCheckRunInput,
    ) -> Result<StartCheckRunOutcome, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => runs::start_or_join_check_run(&mut tx, input))
    }

    pub async fn mark_check_run_running(
        &self,
        run_id: &str,
        links_total: i32,
    ) -> Result<CheckRunRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => runs::mark_check_run_running(&mut tx, run_id, links_total))
    }

    pub async fn mark_check_run_waiting(
        &self,
        run_id: &str,
        wait_reason: CheckRunWaitReason,
    ) -> Result<CheckRunRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => runs::mark_check_run_waiting(&mut tx, run_id, wait_reason))
    }

    pub async fn update_check_run_progress(
        &self,
        run_id: &str,
        links_done: i32,
        current_scope: Option<&str>,
        counts: CheckRunCounts,
        per_link_results: &[CheckRunLinkResult],
    ) -> Result<CheckRunRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => {
            runs::update_check_run_progress(&mut tx, run_id, links_done, current_scope, counts, per_link_results)
        })
    }

    pub async fn finish_check_run(
        &self,
        run_id: &str,
        succeeded: bool,
        counts: CheckRunCounts,
        per_link_results: &[CheckRunLinkResult],
    ) -> Result<(CheckRunRecord, u64), IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => runs::finish_check_run(&mut tx, run_id, succeeded, counts, per_link_results))
    }

    pub async fn get_check_run(
        &self,
        run_id: &str,
    ) -> Result<CheckRunRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => runs::get_check_run(&mut tx, run_id))
    }

    pub async fn latest_check_run(
        &self,
        scope_kind: CheckRunScopeKind,
        project_id: Option<&str>,
    ) -> Result<Option<CheckRunRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => runs::latest_check_run(&mut tx, scope_kind, project_id))
    }

    pub async fn list_run_observers(
        &self,
        run_id: &str,
    ) -> Result<Vec<CheckRunObserverRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => runs::list_run_observers(&mut tx, run_id))
    }

    pub async fn get_installation_settings(
        &self,
    ) -> Result<InstallationIntegrationSettings, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => runs::get_installation_settings(&mut tx))
    }

    pub async fn save_installation_settings(
        &self,
        check_interval_hours: Option<i32>,
        expected_revision: i64,
    ) -> Result<InstallationIntegrationSettings, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => runs::save_installation_settings(&mut tx, check_interval_hours, expected_revision))
    }

    pub async fn pause_all_links_after_restore(
        &self,
    ) -> Result<RestorePauseOutcome, IntegrationStoreError> {
        let (mut tx, _) = self.primary.begin_maintenance(None).await?;
        let outcome = restore::pause_all_links_after_restore(&mut tx).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn reconcile_incarnation(
        &self,
    ) -> Result<IncarnationReconcileOutcome, IntegrationStoreError> {
        let (mut tx, _) = self.primary.begin_maintenance(Some(Lane::Write)).await?;
        let outcome =
            restore::reconcile_incarnation(&mut tx, self.primary.identity().incarnation).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn resume_paused_links(
        &self,
        link_id: Option<&str>,
    ) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => restore::resume_paused_links(&mut tx, link_id))
    }
}
