use checklist_store_core::Error;
use checklist_store_runtime::Store;
use checklist_store_runtime::production::{BackupSchedule, Started};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// The schedule check of the maintenance turn. A refusal pauses checks in
/// memory for `plan.retry_wait()` (15 min hourly, 1 h otherwise).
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
        let wait = plan.retry_wait();
        let result = store.service_backup(plan).await;
        self.pause.record(result.is_err(), Instant::now(), wait);
        report(result, wait);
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

    fn record(&mut self, refused: bool, now: Instant, wait: Duration) {
        self.until = refused.then(|| now + wait);
    }
}

/// Started attempts and refusals go to the service log; Kuma alerts past the
/// schedule threshold (2 h hourly, 26 h legacy 24 h).
fn report(result: Result<Option<Started>, Error>, wait: Duration) {
    match result {
        Ok(Some(Started {
            operation,
            after_failure: Some((failed, code)),
        })) => admitted_after_failure(operation, failed, &code),
        Ok(Some(started)) => admitted(started.operation),
        Ok(None) => (),
        Err(error) => refused(error, wait),
    }
}

fn admitted(operation: Uuid) {
    tracing::info!(%operation, "scheduled verified backup admitted");
}

fn admitted_after_failure(operation: Uuid, failed: Uuid, code: &str) {
    tracing::warn!(%operation, %failed, code, "scheduled verified backup admitted after a failed attempt");
}

fn refused(error: Error, wait: Duration) {
    tracing::warn!(
        code = error.code(),
        wait_seconds = wait.as_secs(),
        "scheduled verified backup refused; pausing schedule checks"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_pause_uses_schedule_retry_wait() {
        let now = Instant::now();
        let day = BackupSchedule::every_hours(24).expect("24h").retry_wait();
        let hour = BackupSchedule::every_hours(1).expect("1h").retry_wait();
        assert_eq!(day, Duration::from_secs(60 * 60));
        assert_eq!(hour, Duration::from_secs(15 * 60));
        let mut pause = Pause::default();
        assert!(pause.ready(now));
        pause.record(true, now, hour);
        assert!(!pause.ready(now + hour - Duration::from_secs(1)));
        assert!(pause.ready(now + hour));
        pause.record(false, now + hour, hour);
        assert!(pause.ready(now + hour));
    }
}
