use super::{Store, backup_schedule};
use checklist_store_runtime::production::HealthNotes;
pub(super) async fn maintenance_turn(
    store: &Store,
    schedule: &mut backup_schedule::ScheduleTurns,
    notes: HealthNotes,
) {
    log_err(
        store.rearm_backup_waiters().await,
        "verified backup wake refused",
    );
    schedule.run(store).await;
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
