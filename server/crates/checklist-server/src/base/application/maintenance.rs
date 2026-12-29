use super::{Store, backup_schedule};
use checklist_api_integrations::registry::shared_provider_registry;
use checklist_integration_edge::IntegrationEdgeClient as Edge;
pub(super) use checklist_integration_runner::server_hook::WritebackSupervisor;
use checklist_integration_runner::server_hook::tick_for_store;
use checklist_integration_writeback as wb;
use checklist_store_integrations::IntegrationStore;
use checklist_store_runtime::production::HealthNotes;
use std::sync::Arc;

pub(super) async fn maintenance_turn(
    store: &Store,
    schedule: &mut backup_schedule::ScheduleTurns,
    writeback: &mut WritebackSupervisor,
    notes: HealthNotes,
) {
    log_err(
        store.rearm_backup_waiters().await,
        "verified backup wake refused",
    );
    schedule.run(store).await;
    integration_turn(store, writeback).await;
    log_err(
        store.retention_scan_turn().await,
        "ticket retention scan refused",
    );
    health_turn(store, notes).await;
    log_err(
        store.settle_failed_deletions().await,
        "failed media deletion settlement refused",
    );
    log_err(
        store.expire_receipts(100).await,
        "receipt retirement turn refused",
    );
    log_err(
        store.prune_retired_capture_locators(500).await,
        "retired backup capture locator cleanup refused",
    );
    log_err(
        store.prune_expired_auth_tokens(200).await,
        "expired auth token cleanup refused",
    );
}

async fn integration_turn(store: &Store, writeback: &mut WritebackSupervisor) {
    let int: IntegrationStore = store.integrations().clone();
    let reg = shared_provider_registry();
    let Some((edge, reg)) = tick_for_store(store.primary(), int.clone(), reg).await else {
        return;
    };
    let (edge, cfg): (Edge, _) = (edge, wb::WritebackWorkerConfig::new("checklist-server"));
    let w =
        wb::WritebackOutboxWorker::new(int, reg, Arc::new(wb::EdgeBridgeExecutor::new(edge)), cfg);
    writeback.try_spawn(async move {
        if let Err(err) = w.drain_once().await {
            tracing::warn!(code = err.code(), "integration write-back drain refused");
        }
    });
}

async fn health_turn(store: &Store, notes: HealthNotes) {
    let failures = match store.observe_due_health(notes).await {
        Ok(failures) => failures,
        refused => return log_err(refused, "activity worker turn refused"),
    };
    for failure in failures {
        let ticket = failure.ticket.as_str();
        tracing::warn!(code = failure.code, ticket, "work health check put off");
    }
}

pub(super) fn log_err<T>(result: Result<T, checklist_store_core::Error>, message: &'static str) {
    if let Err(error) = result {
        tracing::warn!(code = error.code(), "{message}");
    }
}
