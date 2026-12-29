//! Pooled verified-primary outbox action, check run, settings, and restore methods on `IntegrationStore`.
use crate::actions::{self, ActionContextBatch, EnqueueActionInput};
use crate::error::IntegrationStoreError;
use crate::restore::{self, IncarnationReconcileOutcome, RestorePauseOutcome};
use crate::runs::{
    self, MaintenanceSnapshot, ScheduleSnapshot, StartCheckRunInput, StartCheckRunOutcome,
};
use crate::store::{IntegrationStore, delegate_tx, tx_op};
use crate::types::{
    CheckRunCounts, CheckRunLinkResult, CheckRunObserverRecord, CheckRunRecord, CheckRunScopeKind,
    CheckRunWaitReason, InstallationIntegrationSettings, IntegrationActionRecord,
    IntegrationLinkRecord,
};
use checklist_integration_core::{ExternalActionReceipt, IntegrationReasonCode};
use checklist_store_core::Lane;
use time::OffsetDateTime;
use uuid::Uuid;
impl IntegrationStore {
    delegate_tx! { dirty
        pub async fn enqueue_action(&self, input: &EnqueueActionInput) -> IntegrationActionRecord => actions::enqueue_action;
        pub async fn start_or_join_check_run(&self, input: &StartCheckRunInput) -> StartCheckRunOutcome => runs::start_or_join_check_run;
        pub async fn save_installation_settings(&self, check_interval_hours: Option<f64>, expected_revision: i64) -> InstallationIntegrationSettings => runs::save_installation_settings;
        pub async fn resume_paused_links(&self, link_id: Option<&str>) -> Vec<IntegrationLinkRecord> => restore::resume_paused_links;
    }
    delegate_tx! {
        pub async fn next_due_action_at(&self) -> Option<OffsetDateTime> => Lane::Read, actions::next_due_action_at;
        pub async fn lease_due_actions(&self, lease_owner: &str, lease_seconds: i64, limit: i64) -> Vec<IntegrationActionRecord> => Lane::Write, actions::lease_due_actions;
        pub async fn renew_action_leases(&self, action_ids: &[String], lease_owner: &str, lease_seconds: i64) -> Vec<String> => Lane::Write, actions::renew_action_leases;
        pub async fn load_action_contexts(&self, actions: &[IntegrationActionRecord]) -> ActionContextBatch => Lane::Read, actions::load_action_contexts;
        pub async fn record_action_retry(&self, action_id: &str, lease_owner: &str, error_code: IntegrationReasonCode, retry_after_secs: Option<i64>) -> IntegrationActionRecord => Lane::Write, actions::record_action_retry;
        pub async fn record_action_receipt(&self, action_id: &str, lease_owner: &str, receipt: &ExternalActionReceipt) -> IntegrationActionRecord => Lane::Write, actions::record_action_receipt;
        pub async fn list_ticket_actions(&self, project_id: &str, task_id: &str, limit: i64) -> Vec<IntegrationActionRecord> => Lane::Read, actions::list_ticket_actions;
        pub async fn list_active_check_runs(&self) -> Vec<CheckRunRecord> => Lane::Read, runs::list_active_check_runs;
        pub async fn load_schedule_snapshot(&self) -> ScheduleSnapshot => Lane::Read, runs::load_schedule_snapshot;
        pub async fn reclaim_orphaned_running_runs(&self, active_run_ids: &[String], stale_before: Option<OffsetDateTime>) -> Vec<CheckRunRecord> => Lane::Write, runs::reclaim_orphaned_running_runs;
        pub async fn mark_check_run_running(&self, run_id: &str, links_total: i32) -> CheckRunRecord => Lane::Write, runs::mark_check_run_running;
        pub async fn mark_check_run_waiting(&self, run_id: &str, wait_reason: CheckRunWaitReason) -> CheckRunRecord => Lane::Write, runs::mark_check_run_waiting;
        pub async fn update_check_run_progress(&self, run_id: &str, links_done: i32, current_scope: Option<&str>, counts: CheckRunCounts, per_link_results: &[CheckRunLinkResult]) -> CheckRunRecord => Lane::Write, runs::update_check_run_progress;
        pub async fn finish_check_run(&self, run_id: &str, succeeded: bool, counts: CheckRunCounts, per_link_results: &[CheckRunLinkResult]) -> (CheckRunRecord, u64) => Lane::Write, runs::finish_check_run;
        pub async fn get_check_run(&self, run_id: &str) -> CheckRunRecord => Lane::Read, runs::get_check_run;
        pub async fn latest_check_run(&self, scope_kind: CheckRunScopeKind, project_id: Option<&str>) -> Option<CheckRunRecord> => Lane::Read, runs::latest_check_run;
        pub async fn latest_finished_check_run(&self, scope_kind: CheckRunScopeKind, project_id: Option<&str>) -> Option<CheckRunRecord> => Lane::Read, runs::latest_finished_check_run;
        pub async fn get_observer_by_operation(&self, operation_id: Uuid) -> Option<CheckRunObserverRecord> => Lane::Read, runs::get_observer_by_operation;
        pub async fn list_run_observers(&self, run_id: &str) -> Vec<CheckRunObserverRecord> => Lane::Read, runs::list_run_observers;
        pub async fn get_installation_settings(&self) -> InstallationIntegrationSettings => Lane::Read, runs::get_installation_settings;
    }
    pub async fn run_maintenance_snapshot(
        &self,
        active_run_ids: &[String],
        stale_before: Option<OffsetDateTime>,
    ) -> Result<MaintenanceSnapshot, IntegrationStoreError> {
        let incarnation = self.primary.identity().incarnation;
        tx_op!(self, Lane::Write, tx => runs::run_maintenance_snapshot(&mut tx, incarnation, active_run_ids, stale_before))
    }
    pub async fn reconcile_unattached_check_observers(
        &self,
    ) -> Result<Vec<CheckRunRecord>, IntegrationStoreError> {
        let incarnation = self.primary.identity().incarnation;
        tx_op!(self, Lane::Write, tx => runs::reconcile_unattached_check_observers(&mut tx, incarnation))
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
}
