//! The service task that settles interrupted upload commits (CL-784).

use super::turn;
use checklist_object_operations::backend::Maintenance;
use checklist_store_core::{Error, Primary};
use std::{sync::Arc, time::Duration};
use tokio::{
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, interval_at},
};

/// The pause between turns. An interruption already waits 5 minutes for the reclaim turn
/// and 10 more for its issuer's replay before a turn may settle it.
const RECONCILE_EVERY: Duration = Duration::from_secs(60);

/// Settle interrupted upload commits on their own task, so a long Garage read-back never
/// holds up the job lanes. `primary` is the job workers' verified primary, so its guard
/// and the store's fences stop this task's writes too. `log` receives each turn's
/// refusals. `None` without storage.
pub fn spawn(
    maintenance: Option<Arc<Maintenance>>,
    primary: Arc<Primary>,
    log: fn(Vec<Error>),
) -> Option<JoinHandle<()>> {
    let maintenance = maintenance?;
    Some(tokio::spawn(async move {
        let mut ticks = interval_at(Instant::now() + RECONCILE_EVERY, RECONCILE_EVERY);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let (_, refused) = turn(&maintenance, &primary).await;
            log(refused);
        }
    }))
}
