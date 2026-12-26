//! Write-admission cooperation gate (`docs/external-integrations.md` §3.3 #3).
//!
//! Before each link and before each database write, the runner checks this gate
//! so check runs yield cleanly during backup capture, deploy switches, or server
//! quiescence without holding any database lock.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use checklist_store_core::{Error as StoreError, Lane, Primary};
use checklist_store_integrations::{CheckRunWaitReason, IntegrationStore};

use crate::error::RunnerError;
use crate::processor::{CheckRunEvent, CheckRunEventSink};

/// Dyn-compatible `Send` boxed future returned by async runner traits.
pub type RunnerFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Current write-admission availability observed by the check runner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteAdmissionStatus {
    Open,
    Closed(CheckRunWaitReason),
}

impl WriteAdmissionStatus {
    /// True when write admission is currently open.
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    /// Reason why admission is closed, if any.
    pub const fn wait_reason(self) -> Option<CheckRunWaitReason> {
        match self {
            Self::Open => None,
            Self::Closed(reason) => Some(reason),
        }
    }
}

/// Gate inspected before scheduling, starting a link, or committing a write.
pub trait WriteAdmissionGate: Send + Sync {
    /// Non-blocking check returning whether write admission is open or closed.
    fn check_admission(&self) -> RunnerFuture<'_, WriteAdmissionStatus>;
}

/// Production `WriteAdmissionGate` backed by Checklist's verified `Primary`
/// write fence (`Lane::Write`, non-blocking `NOWAIT` probe) plus server quiescence.
#[derive(Clone)]
pub struct PrimaryWriteAdmissionGate {
    primary: Arc<Primary>,
    quiescing: Arc<AtomicBool>,
}

impl PrimaryWriteAdmissionGate {
    /// Bind a write-admission gate to `primary` and the server's `quiescing` flag.
    pub fn new(primary: Arc<Primary>, quiescing: Arc<AtomicBool>) -> Self {
        Self { primary, quiescing }
    }

    async fn probe(&self) -> WriteAdmissionStatus {
        if self.quiescing.load(Ordering::Acquire) {
            return WriteAdmissionStatus::Closed(CheckRunWaitReason::Quiescence);
        }
        match self.primary.begin_with(Lane::Write, false).await {
            Ok((tx, installation)) => {
                drop(tx);
                status_for_writable(installation.writable)
            }
            Err(err) => WriteAdmissionStatus::Closed(classify_primary_error(&err)),
        }
    }
}

const fn status_for_writable(writable: bool) -> WriteAdmissionStatus {
    if writable {
        WriteAdmissionStatus::Open
    } else {
        WriteAdmissionStatus::Closed(CheckRunWaitReason::WriteAdmissionClosed)
    }
}

fn classify_primary_error(err: &StoreError) -> CheckRunWaitReason {
    if err.sqlstate() == Some("55P03") {
        return CheckRunWaitReason::BackupCapture;
    }
    CheckRunWaitReason::WriteAdmissionClosed
}

impl WriteAdmissionGate for PrimaryWriteAdmissionGate {
    fn check_admission(&self) -> RunnerFuture<'_, WriteAdmissionStatus> {
        Box::pin(self.probe())
    }
}

pub(crate) struct AdmissionWaitCtx<'a> {
    pub(crate) store: &'a IntegrationStore,
    pub(crate) gate: &'a dyn WriteAdmissionGate,
    pub(crate) events: &'a dyn CheckRunEventSink,
    pub(crate) run_id: &'a str,
    pub(crate) project_id: Option<&'a str>,
    pub(crate) links_total: i32,
    pub(crate) resume_to_running: bool,
    pub(crate) poll_interval: Duration,
    pub(crate) max_wait: Option<Duration>,
}

/// Yield without holding any DB lock while write admission is closed, transitioning
/// the check run to `waiting` and back to `running` once admission reopens (§3.3 #3).
pub(crate) async fn wait_until_admission_open(
    ctx: &AdmissionWaitCtx<'_>,
) -> Result<(), RunnerError> {
    let started = Instant::now();
    let mut waited = false;
    let mut last_reason = None;
    loop {
        match ctx.gate.check_admission().await {
            WriteAdmissionStatus::Open => {
                resume_if_waited(ctx, waited).await;
                return Ok(());
            }
            WriteAdmissionStatus::Closed(reason) => {
                record_wait_reason(ctx, reason, &mut last_reason).await;
                waited = true;
                check_deadline(started, ctx.max_wait)?;
                tokio::time::sleep(ctx.poll_interval).await;
            }
        }
    }
}

async fn resume_if_waited(ctx: &AdmissionWaitCtx<'_>, waited: bool) {
    if !waited || !ctx.resume_to_running {
        return;
    }
    let _ = ctx
        .store
        .mark_check_run_running(ctx.run_id, ctx.links_total)
        .await;
    ctx.events.on_event(CheckRunEvent::Running {
        run_id: ctx.run_id.to_owned(),
        project_id: ctx.project_id.map(str::to_owned),
        links_total: ctx.links_total,
    });
}

async fn record_wait_reason(
    ctx: &AdmissionWaitCtx<'_>,
    reason: CheckRunWaitReason,
    last_reason: &mut Option<CheckRunWaitReason>,
) {
    if *last_reason == Some(reason) {
        return;
    }
    let _ = ctx.store.mark_check_run_waiting(ctx.run_id, reason).await;
    ctx.events.on_event(CheckRunEvent::Waiting {
        run_id: ctx.run_id.to_owned(),
        project_id: ctx.project_id.map(str::to_owned),
        reason,
    });
    *last_reason = Some(reason);
}

fn check_deadline(started: Instant, max_wait: Option<Duration>) -> Result<(), RunnerError> {
    if max_wait.is_some_and(|limit| started.elapsed() >= limit) {
        return Err(RunnerError::Aborted(
            "timed out waiting for write admission to reopen".into(),
        ));
    }
    Ok(())
}
