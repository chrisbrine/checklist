//! On-access integration maintenance tick and next-probe deadline calculation (`CL-1030`).

use std::future::Future;
use std::sync::Arc;

use checklist_store_core::Error as StoreError;
use checklist_store_integrations::{
    CheckRunRecord, CheckRunState, IntegrationStore, IntegrationStoreError,
    ORPHAN_RUNNING_STALE_SECONDS, ScheduleSnapshot,
};
use time::{Duration, OffsetDateTime};

use crate::admission::WriteAdmissionStatus;
use crate::error::RunnerError;
use crate::schedule::{
    ScheduleEvaluation, ScheduleSkipReason, ScheduledCheckOutcome, compute_next_automatic_run_at,
    evaluate_global_schedule, maybe_enqueue_scheduled_global_check,
};

use super::IntegrationRuntime;
use super::trigger::{SHORT_RETRY_DELAY_MS, datetime_to_epoch_ms, now_epoch_ms};

/// Outcome of one on-access integration maintenance pass used to compute the next fast-path probe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaintenanceTickReport {
    /// Earliest timestamp when the next automatic check or stale-run reclaim is due, if any.
    pub(super) next_probe_at: Option<OffsetDateTime>,
    /// True when write admission was closed, a run is `Queued`/`Waiting`, or a transient error occurred.
    pub(super) needs_short_retry: bool,
    /// True when the primary latch is permanently fenced (`StoreError::Fenced`).
    pub(super) fenced: bool,
}

impl MaintenanceTickReport {
    const fn retry() -> Self {
        Self {
            next_probe_at: None,
            needs_short_retry: true,
            fenced: false,
        }
    }

    const fn fenced() -> Self {
        Self {
            next_probe_at: None,
            needs_short_retry: false,
            fenced: true,
        }
    }
}

fn is_fenced(err: &IntegrationStoreError) -> bool {
    matches!(err, IntegrationStoreError::Store(StoreError::Fenced))
}

/// Run one full on-access integration pass: execute `maintenance_tick` (which aborts
/// immediately with zero DB queries if the primary latch is fenced), drain due write-back
/// actions via caller-supplied `drain_writeback`, and compute the exact next fast-path
/// probe epoch millisecond (`i64::MAX` when idle or fenced).
pub async fn run_access_pass<F, Fut>(
    runtime: Option<Arc<IntegrationRuntime>>,
    drain_writeback: F,
) -> i64
where
    F: FnOnce(Arc<IntegrationRuntime>) -> Fut,
    Fut: Future<Output = bool>,
{
    let Some(rt) = runtime else {
        return i64::MAX;
    };
    let tick = rt.maintenance_tick().await;
    if tick.fenced {
        return i64::MAX;
    }
    let drain_needs_retry = drain_writeback(Arc::clone(&rt)).await;
    compute_next_probe_ms(rt.store(), tick, drain_needs_retry).await
}

enum NextActionLookup {
    Due(Option<i64>),
    Fenced,
    Retry,
}

async fn compute_next_probe_ms(
    store: &IntegrationStore,
    tick: MaintenanceTickReport,
    drain_needs_retry: bool,
) -> i64 {
    let now_ms = now_epoch_ms();
    let retry_ms = now_ms.saturating_add(SHORT_RETRY_DELAY_MS);
    let mut next_ms = tick.next_probe_at.map_or(i64::MAX, datetime_to_epoch_ms);
    let mut needs_retry = tick.needs_short_retry || drain_needs_retry;
    if !drain_needs_retry {
        match lookup_next_action_ms(store).await {
            NextActionLookup::Due(Some(action_ms)) => next_ms = next_ms.min(action_ms),
            NextActionLookup::Due(None) => {}
            NextActionLookup::Fenced => return i64::MAX,
            NextActionLookup::Retry => needs_retry = true,
        }
    }
    if needs_retry {
        next_ms = next_ms.min(retry_ms);
    }
    next_ms
}

async fn lookup_next_action_ms(store: &IntegrationStore) -> NextActionLookup {
    match store.next_due_action_at().await {
        Ok(ts) => NextActionLookup::Due(ts.map(datetime_to_epoch_ms)),
        Err(err) if is_fenced(&err) => NextActionLookup::Fenced,
        Err(err) => {
            tracing::warn!(code = err.code(), "integration next-due lookup refused");
            NextActionLookup::Retry
        }
    }
}

impl IntegrationRuntime {
    /// Execute one non-blocking on-access integration maintenance pass: reclaim orphans,
    /// reconcile unattached observers, spawn queued/waiting runs, enqueue an automatic global
    /// check when due, and return the next-probe report (§3.1–§3.2, `CL-1030`).
    pub async fn maintenance_tick(&self) -> MaintenanceTickReport {
        let snapshot = match self.run_maintenance_snapshot().await {
            Ok(snap) => snap,
            Err(err) if is_fenced(&err) => return MaintenanceTickReport::fenced(),
            Err(err) => {
                warn_refusal("integration check maintenance snapshot", err.code());
                return MaintenanceTickReport::retry();
            }
        };
        if snapshot.reclaimed_count > 0 {
            tracing::warn!(
                count = snapshot.reclaimed_count,
                "reclaimed orphaned running integration check runs"
            );
        }
        let (has_queued_or_waiting, earliest_stale) = self.spawn_active_runs(snapshot.active_runs);
        self.evaluate_schedule(snapshot.schedule, earliest_stale, has_queued_or_waiting)
            .await
    }

    fn spawn_active_runs(&self, runs: Vec<CheckRunRecord>) -> (bool, Option<OffsetDateTime>) {
        let mut has_queued_or_waiting = false;
        let mut earliest_stale = None;
        for run in runs {
            self.handle_active_run(run, &mut has_queued_or_waiting, &mut earliest_stale);
        }
        (has_queued_or_waiting, earliest_stale)
    }

    fn handle_active_run(
        &self,
        run: CheckRunRecord,
        has_queued_or_waiting: &mut bool,
        earliest_stale: &mut Option<OffsetDateTime>,
    ) {
        match run.state {
            CheckRunState::Queued | CheckRunState::Waiting => {
                *has_queued_or_waiting = true;
                self.spawn_check_run(run.id);
            }
            CheckRunState::Running => {
                let stale = run.started_at.unwrap_or(run.created_at)
                    + Duration::seconds(ORPHAN_RUNNING_STALE_SECONDS);
                *earliest_stale = earliest_opt(*earliest_stale, Some(stale));
            }
            CheckRunState::Succeeded | CheckRunState::Failed => {}
        }
    }

    async fn evaluate_schedule(
        &self,
        sched: ScheduleSnapshot,
        earliest_stale: Option<OffsetDateTime>,
        has_queued_or_waiting: bool,
    ) -> MaintenanceTickReport {
        let now = OffsetDateTime::now_utc();
        if evaluate_global_schedule(
            sched.settings,
            sched.latest_global.as_ref(),
            sched.has_eligible_link,
            WriteAdmissionStatus::Open,
            now,
        ) != ScheduleEvaluation::DueNow
        {
            let next_auto = compute_next_automatic_run_at(
                sched.settings,
                sched.latest_global.as_ref(),
                sched.has_eligible_link,
                now,
            );
            return MaintenanceTickReport {
                next_probe_at: earliest_opt(earliest_stale, next_auto),
                needs_short_retry: has_queued_or_waiting,
                fenced: false,
            };
        }
        self.enqueue_due_global(now, earliest_stale, has_queued_or_waiting)
            .await
    }

    async fn enqueue_due_global(
        &self,
        now: OffsetDateTime,
        earliest_stale: Option<OffsetDateTime>,
        has_queued_or_waiting: bool,
    ) -> MaintenanceTickReport {
        match maybe_enqueue_scheduled_global_check(&self.store, self.admission.as_ref(), now).await
        {
            Ok(ScheduledCheckOutcome::Enqueued(run)) => {
                let stale = run.created_at + Duration::seconds(ORPHAN_RUNNING_STALE_SECONDS);
                self.spawn_check_run(run.id);
                MaintenanceTickReport {
                    next_probe_at: earliest_opt(earliest_stale, Some(stale)),
                    needs_short_retry: has_queued_or_waiting,
                    fenced: false,
                }
            }
            Ok(ScheduledCheckOutcome::Skipped(ScheduleSkipReason::AdmissionClosed(_))) => {
                MaintenanceTickReport::retry()
            }
            Ok(ScheduledCheckOutcome::Skipped(ScheduleSkipReason::IntervalNotElapsed {
                next_run_at,
            })) => MaintenanceTickReport {
                next_probe_at: earliest_opt(earliest_stale, Some(next_run_at)),
                needs_short_retry: has_queued_or_waiting,
                fenced: false,
            },
            Ok(ScheduledCheckOutcome::Skipped(ScheduleSkipReason::AlreadyActive)) => {
                MaintenanceTickReport {
                    next_probe_at: earliest_stale,
                    needs_short_retry: true,
                    fenced: false,
                }
            }
            Ok(ScheduledCheckOutcome::Skipped(_)) => MaintenanceTickReport {
                next_probe_at: earliest_stale,
                needs_short_retry: has_queued_or_waiting,
                fenced: false,
            },
            Err(RunnerError::Store(ref err)) if is_fenced(err) => MaintenanceTickReport::fenced(),
            Err(err) => {
                log_schedule_refusal(&err);
                MaintenanceTickReport::retry()
            }
        }
    }
}

fn earliest_opt(a: Option<OffsetDateTime>, b: Option<OffsetDateTime>) -> Option<OffsetDateTime> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn warn_refusal(operation: &'static str, code: &str) {
    tracing::warn!(
        operation,
        code,
        "integration check maintenance step refused"
    );
}

fn log_schedule_refusal(err: &RunnerError) {
    tracing::warn!(
        code = err.code(),
        "scheduled integration check evaluation refused"
    );
}
