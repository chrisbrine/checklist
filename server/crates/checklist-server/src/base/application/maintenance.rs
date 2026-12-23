use super::{Store, backup_schedule};

pub(super) async fn maintenance_turn(store: &Store, schedule: &mut backup_schedule::ScheduleTurns) {
    log_err(
        store.rearm_backup_waiters().await,
        "verified backup wake refused",
    );
    schedule.run(store).await;
    log_err(
        store.retention_scan_turn().await,
        "ticket retention scan refused",
    );
    log_err(
        store.observe_due_health().await,
        "activity worker turn refused",
    );
    log_err(
        store.settle_failed_deletions().await,
        "failed media deletion settlement refused",
    );
    log_err(
        store.expire_receipts(100).await,
        "receipt retirement turn refused",
    );
}

pub(super) fn log_err<T>(result: Result<T, checklist_store_core::Error>, message: &'static str) {
    if let Err(error) = result {
        tracing::warn!(code = error.code(), "{message}");
    }
}
