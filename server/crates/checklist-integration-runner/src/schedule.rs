//! Automatic global check scheduler (`docs/external-integrations.md` §3.1).
//!
//! Runs inside `checklist-server`'s 30-second maintenance loop as principal
//! `service:integration-check`, never starting an agent turn, model, or CLI runtime.

use std::collections::HashSet;

use checklist_store_integrations::{
    CheckRunRecord, CheckRunScopeKind, CheckRunState, CheckRunTrigger, CheckRunWaitReason,
    ConnectionRecord, ConnectionState, InstallationIntegrationSettings, IntegrationLinkRecord,
    IntegrationStore, LinkState,
};
use time::{Duration, OffsetDateTime};

use crate::admission::{WriteAdmissionGate, WriteAdmissionStatus};
use crate::admit::{CheckScope, CheckStartRequest, start_or_join_check};
use crate::error::RunnerError;
use crate::health::is_active_run_state;

/// Internal service principal owning automatic global issue checks (§3.1, §8.1).
pub const SERVICE_INTEGRATION_CHECK_PRINCIPAL: &str = "service:integration-check";
/// Minimum permitted non-null automatic check interval in hours (§3.1).
pub const MIN_CHECK_INTERVAL_HOURS: f64 = *InstallationIntegrationSettings::HOURS.start();
/// Maximum permitted non-null automatic check interval in hours (§3.1).
pub const MAX_CHECK_INTERVAL_HOURS: f64 = *InstallationIntegrationSettings::HOURS.end();
/// Minimum cooldown after a failed automatic global check before retrying (§3.1 #5).
pub const FAILED_AUTO_CHECK_RETRY_SECONDS: i64 = 3_600;

/// Why an automatic global check turn did not enqueue a new run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduleSkipReason {
    Disabled,
    InvalidInterval,
    NoEligibleLinks,
    AdmissionClosed(CheckRunWaitReason),
    AlreadyActive,
    IntervalNotElapsed { next_run_at: OffsetDateTime },
}

/// Pure evaluation result of the automatic global check predicate (§3.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduleEvaluation {
    DueNow,
    Skip(ScheduleSkipReason),
}

/// Result of `maybe_enqueue_scheduled_global_check`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScheduledCheckOutcome {
    Enqueued(CheckRunRecord),
    Skipped(ScheduleSkipReason),
}

/// True when at least one active link references an active connection (§3.1 #2).
pub fn has_active_link_with_active_connection(
    links: &[IntegrationLinkRecord],
    connections: &[ConnectionRecord],
) -> bool {
    let active_conns: HashSet<&str> = connections
        .iter()
        .filter(|c| c.state == ConnectionState::Active)
        .map(|c| c.id.as_str())
        .collect();
    links
        .iter()
        .any(|l| l.state == LinkState::Active && active_conns.contains(l.connection_id.as_str()))
}

/// Compute when the next automatic global check is due (§3.1, §3.3 #6).
/// Returns `None` when automatic checks are off, no active link/connection exists,
/// or a global check run is already active.
pub fn compute_next_automatic_run_at(
    settings: InstallationIntegrationSettings,
    latest_global: Option<&CheckRunRecord>,
    has_eligible_links: bool,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let hours = valid_interval_hours(settings.check_interval_hours)?;
    if !has_eligible_links {
        return None;
    }
    let Some(last) = latest_global else {
        return Some(now);
    };
    if is_active_run_state(last.state) {
        return None;
    }
    Some(due_timestamp_after(last, hours))
}

/// Pure trigger predicate for the automatic global check (§3.1 #1–#5).
pub fn evaluate_global_schedule(
    settings: InstallationIntegrationSettings,
    latest_global: Option<&CheckRunRecord>,
    has_eligible_links: bool,
    admission: WriteAdmissionStatus,
    now: OffsetDateTime,
) -> ScheduleEvaluation {
    let hours = match settings.check_interval_hours {
        None => return ScheduleEvaluation::Skip(ScheduleSkipReason::Disabled),
        Some(h) if valid_interval_hours(Some(h)).is_none() => {
            return ScheduleEvaluation::Skip(ScheduleSkipReason::InvalidInterval);
        }
        Some(h) => h,
    };
    if !has_eligible_links {
        return ScheduleEvaluation::Skip(ScheduleSkipReason::NoEligibleLinks);
    }
    if let WriteAdmissionStatus::Closed(reason) = admission {
        return ScheduleEvaluation::Skip(ScheduleSkipReason::AdmissionClosed(reason));
    }
    evaluate_against_latest(latest_global, hours, now)
}

fn evaluate_against_latest(
    latest_global: Option<&CheckRunRecord>,
    interval_hours: f64,
    now: OffsetDateTime,
) -> ScheduleEvaluation {
    let Some(last) = latest_global else {
        return ScheduleEvaluation::DueNow;
    };
    if is_active_run_state(last.state) {
        return ScheduleEvaluation::Skip(ScheduleSkipReason::AlreadyActive);
    }
    let due_at = due_timestamp_after(last, interval_hours);
    if now >= due_at {
        ScheduleEvaluation::DueNow
    } else {
        ScheduleEvaluation::Skip(ScheduleSkipReason::IntervalNotElapsed {
            next_run_at: due_at,
        })
    }
}

fn due_timestamp_after(last: &CheckRunRecord, interval_hours: f64) -> OffsetDateTime {
    if last.state == CheckRunState::Failed && last.trigger == CheckRunTrigger::Schedule {
        let failed_at = last
            .finished_at
            .or(last.started_at)
            .unwrap_or(last.created_at);
        return failed_at + Duration::seconds(FAILED_AUTO_CHECK_RETRY_SECONDS);
    }
    let started = last.started_at.unwrap_or(last.created_at);
    started + InstallationIntegrationSettings::interval_duration(interval_hours)
}

fn valid_interval_hours(hours: Option<f64>) -> Option<f64> {
    hours.filter(|h| (MIN_CHECK_INTERVAL_HOURS..=MAX_CHECK_INTERVAL_HOURS).contains(h))
}

/// Evaluate the automatic global check schedule from the HTTP process's 30-second
/// maintenance loop and enqueue one `service:integration-check` global run when due (§3.1).
pub async fn maybe_enqueue_scheduled_global_check(
    store: &IntegrationStore,
    admission: &dyn WriteAdmissionGate,
    now: OffsetDateTime,
) -> Result<ScheduledCheckOutcome, RunnerError> {
    let settings = store.get_installation_settings().await?;
    if settings.check_interval_hours.is_none() {
        return Ok(ScheduledCheckOutcome::Skipped(ScheduleSkipReason::Disabled));
    }
    let admission_status = admission.check_admission().await;
    if let WriteAdmissionStatus::Closed(reason) = admission_status {
        return Ok(ScheduledCheckOutcome::Skipped(
            ScheduleSkipReason::AdmissionClosed(reason),
        ));
    }
    let eligible = has_eligible_active_link(store).await?;
    let latest_global = store
        .latest_check_run(CheckRunScopeKind::Global, None)
        .await?;
    match evaluate_global_schedule(
        settings,
        latest_global.as_ref(),
        eligible,
        admission_status,
        now,
    ) {
        ScheduleEvaluation::Skip(reason) => Ok(ScheduledCheckOutcome::Skipped(reason)),
        ScheduleEvaluation::DueNow => enqueue_automatic_global(store).await,
    }
}

async fn has_eligible_active_link(store: &IntegrationStore) -> Result<bool, RunnerError> {
    let links = store.list_active_links().await?;
    if links.is_empty() {
        return Ok(false);
    }
    let active_conns = store
        .list_connections(None, Some(ConnectionState::Active), 200)
        .await?;
    Ok(has_active_link_with_active_connection(
        &links,
        &active_conns,
    ))
}

async fn enqueue_automatic_global(
    store: &IntegrationStore,
) -> Result<ScheduledCheckOutcome, RunnerError> {
    let accepted = start_or_join_check(
        store,
        &CheckStartRequest {
            scope: CheckScope::Global,
            trigger: CheckRunTrigger::Schedule,
            triggered_by: SERVICE_INTEGRATION_CHECK_PRINCIPAL.to_owned(),
            observer_operation_id: None,
        },
    )
    .await?;
    if accepted.joined {
        Ok(ScheduledCheckOutcome::Skipped(
            ScheduleSkipReason::AlreadyActive,
        ))
    } else {
        Ok(ScheduledCheckOutcome::Enqueued(
            store.get_check_run(&accepted.run_id).await?,
        ))
    }
}
