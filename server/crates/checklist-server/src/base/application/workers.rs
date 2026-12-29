//! The background work of the application, in three loops that never wait for each other: the
//! check of the primary guard, the job lanes and the maintenance turns.
use super::{
    Store, backup_schedule,
    maintenance::{log_err, maintenance_turn},
};
use checklist_object_operations::backend::Maintenance;
use checklist_store_core::Error;
use checklist_store_runtime::{
    identity::IdentityService,
    production::{HealthNotes, LaneDriver, OperationServices},
};
use futures_util::future::{Either, FutureExt, select, select_all};
use sqlx::{Postgres, pool::PoolConnection};
use std::{pin::pin, sync::Arc, time::Duration};
use tokio::{
    sync::Mutex,
    task::JoinHandle,
    time::{Instant, Interval, MissedTickBehavior, interval, interval_at, timeout},
};
use uuid::Uuid;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) fn spawn_background(
    handles: &mut Vec<JoinHandle<()>>,
    source: Option<Arc<Maintenance>>,
    stores: [Arc<Store>; 3],
    (identity, services, notes): (Arc<IdentityService>, OperationServices, HealthNotes),
    (primary, lanes): (PoolConnection<Postgres>, LaneDriver),
) {
    handles.extend(super::startup::upload_reconcile(source, &stores[1]));
    handles.push(tokio::spawn(workers(
        stores,
        identity,
        (services, notes),
        primary,
        lanes,
    )));
}
/// Runs until the primary guard is lost. The loop that notices the loss blocks the stores, and its
/// end drops the other two loops with whatever they were doing.
pub(super) async fn workers(
    stores: [Arc<Store>; 3],
    identity: Arc<IdentityService>,
    (services, notes): (OperationServices, HealthNotes),
    primary: PoolConnection<Postgres>,
    lanes: LaneDriver,
) {
    let guard = Guard {
        primary: Mutex::new(primary),
        stores: &stores,
    };
    let schedule = backup_schedule::ScheduleTurns::new(services.backup_schedule);
    select_all([
        watch_primary(&guard).boxed(),
        run_jobs(&guard, &identity, &services, lanes).boxed(),
        run_maintenance(&guard, schedule, notes).boxed(),
    ])
    .await;
}
/// The connection that holds the primary lock. Every pass and turn checks it first, one at a time.
struct Guard<'a> {
    primary: Mutex<PoolConnection<Postgres>>,
    stores: &'a [Arc<Store>; 3],
}
impl Guard<'_> {
    async fn holds(&self) -> bool {
        let mut primary = self.primary.lock().await;
        let check = sqlx::query("SELECT 1").execute(&mut **primary);
        if matches!(timeout(Duration::from_secs(3), check).await, Ok(Ok(_))) {
            return true;
        }
        for store in self.stores {
            store.block_primary();
        }
        tracing::error!("verified primary guard disconnected");
        false
    }
    fn worker(&self) -> &Store {
        &self.stores[1]
    }
}
fn skip_missed(mut timer: Interval) -> Interval {
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    timer
}
/// Notice a lost primary also while a long pass or turn runs.
async fn watch_primary(guard: &Guard<'_>) {
    let mut timer = skip_missed(interval(Duration::from_secs(5)));
    loop {
        timer.tick().await;
        if !guard.holds().await {
            return;
        }
    }
}
async fn run_jobs(
    guard: &Guard<'_>,
    identity: &IdentityService,
    services: &OperationServices,
    mut lanes: LaneDriver,
) {
    let owner = Uuid::new_v4();
    loop {
        lanes.ready().await;
        if !guard.holds().await {
            return;
        }
        log_all(identity.job_pass(&mut lanes, owner, services).await);
    }
}
pub(super) fn log_all(errors: Vec<Error>) {
    for error in errors {
        tracing::warn!(code = error.code(), "job worker turn refused");
    }
}
/// One turn at a time. A turn that outlasts its interval is followed by one turn, not by several.
async fn run_maintenance(
    guard: &Guard<'_>,
    mut schedule: backup_schedule::ScheduleTurns,
    notes: HealthNotes,
) {
    let mut turns = skip_missed(interval(Duration::from_secs(30)));
    let mut partitions = skip_missed(interval_at(Instant::now() + DAY, DAY));
    loop {
        let turn = matches!(
            select(pin!(turns.tick()), pin!(partitions.tick())).await,
            Either::Left(_)
        );
        if !guard.holds().await {
            return;
        }
        if turn {
            maintenance_turn(guard.worker(), &mut schedule, notes).await;
        } else {
            log_err(
                guard.worker().prepare_event_window().await,
                "event window maintenance refused",
            );
        }
    }
}
