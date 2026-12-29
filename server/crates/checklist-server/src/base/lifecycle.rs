use super::health::Probes;
use checklist_store_runtime::Store;
use std::{panic::Location, time::Duration};
use tokio::time::timeout;

pub(super) fn migrate_probe(migrate: bool, probes: &Probes, postgres: sqlx::PgPool) {
    if migrate {
        tokio::spawn(run_startup_migration(probes.clone(), postgres));
    }
}

async fn run_startup_migration(probes: Probes, postgres: sqlx::PgPool) {
    let run = Store::migrate(&postgres, checklist_store_migrations::migrator());
    if matches!(timeout(Duration::from_secs(60), run).await, Ok(Ok(()))) {
        probes.finish_starting();
    } else {
        tracing::error!("startup migration did not complete");
    }
}

pub(super) fn log_listening() {
    tracing::info!(target: "checklist_server::base", "server listening");
}

pub(super) fn log_stopped() {
    tracing::info!(target: "checklist_server::base", "server stopped");
}

pub(super) fn log_panic_location(location: Option<&Location<'_>>) {
    tracing::error!(
        target: "checklist_server::base",
        file = location.map(Location::file),
        line = location.map(Location::line),
        column = location.map(Location::column),
        "server task panicked"
    );
}
