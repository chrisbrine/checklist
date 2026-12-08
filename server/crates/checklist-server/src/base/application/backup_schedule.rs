use checklist_store_core::Error;
use checklist_store_runtime::Store;
use checklist_store_runtime::production::{BackupSchedule, Started};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// A refused schedule check waits this long in memory before the next check.
const REFUSAL_WAIT: Duration = Duration::from_secs(60 * 60);

/// The schedule check of the maintenance turn. A refusal pauses the checks
/// for one hour, so a persistent fault gives one warn line each hour.
pub(super) struct ScheduleTurns {
    plan: Option<BackupSchedule>,
    pause: Pause,
}

impl ScheduleTurns {
    pub(super) fn new(plan: Option<BackupSchedule>) -> Self {
        Self {
            plan,
            pause: Pause::default(),
        }
    }

    pub(super) async fn run(&mut self, store: &Store) {
        let Some(plan) = self.plan else { return };
        if !self.pause.ready(Instant::now()) {
            return;
        }
        let result = store.service_backup(plan).await;
        self.pause.record(result.is_err(), Instant::now());
        report(result);
    }
}

#[derive(Default)]
struct Pause {
    until: Option<Instant>,
}

impl Pause {
    fn ready(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now >= until)
    }

    fn record(&mut self, refused: bool, now: Instant) {
        self.until = refused.then(|| now + REFUSAL_WAIT);
    }
}

/// Each started attempt and each schedule refusal goes to the service log.
/// A failed capture also stays in owner backup attention until a verified
/// backup clears it, and the Kuma backup-age push turns down at 26 hours.
fn report(result: Result<Option<Started>, Error>) {
    match result {
        Ok(Some(Started {
            operation,
            after_failure: Some((failed, code)),
        })) => admitted_after_failure(operation, failed, &code),
        Ok(Some(started)) => admitted(started.operation),
        Ok(None) => (),
        Err(error) => refused(error),
    }
}

fn admitted(operation: Uuid) {
    tracing::info!(%operation, "scheduled verified backup admitted");
}

fn admitted_after_failure(operation: Uuid, failed: Uuid, code: &str) {
    tracing::warn!(%operation, %failed, code, "scheduled verified backup admitted after a failed attempt");
}

fn refused(error: Error) {
    tracing::warn!(
        code = error.code(),
        "scheduled verified backup refused; next check in 1 hour"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_pauses_checks_for_one_hour() {
        let now = Instant::now();
        let mut pause = Pause::default();
        assert!(pause.ready(now));
        pause.record(true, now);
        assert!(!pause.ready(now + REFUSAL_WAIT - Duration::from_secs(1)));
        assert!(pause.ready(now + REFUSAL_WAIT));
        pause.record(false, now + REFUSAL_WAIT);
        assert!(pause.ready(now + REFUSAL_WAIT));
    }
}
