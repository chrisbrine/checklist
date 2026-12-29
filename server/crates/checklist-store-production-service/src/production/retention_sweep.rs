//! Cross-ticket and cross-turn shared receipt sweep cache (CL-888).

mod drive;
mod idle;
mod state;
#[cfg(test)]
mod tests;

pub(super) use idle::retention_scan_turn_inner;
pub(super) use state::IdleCursor;
pub use state::RetentionSweep;

use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::maintenance::Sweep;
use checklist_store_records_service::retention_records::{
    ReadyPurgeTicket, due_tickets, precheck_purge_batch,
};
use checklist_store_retention::retention_records::DueTicket;
use drive::{build_scan, run_no_scan, run_no_scan_prefix, run_with_scan, settle_scan_error};
use state::{ActiveProjectScan, ScanStep, catch_up_scan, take_placeholder};
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

const BATCH_MAX_KEYS: usize = 8_000;
const TURN_SLICE: Duration = Duration::from_secs(4);

pub(super) struct Turn<'a> {
    pub(super) primary: &'a Primary,
    pub(super) sweep: &'a RetentionSweep,
    pub(super) project: &'a str,
}

pub(super) async fn scan_due_tickets(
    primary: &Primary,
    sweep: &RetentionSweep,
    project: &str,
    next: &mut Sweep,
) -> Result<Option<Error>, Error> {
    let due = due_tickets(primary, project, next.ticket.as_deref()).await?;
    scan_due_tickets_loaded(primary, sweep, project, next, due).await
}

pub(super) async fn scan_due_tickets_loaded(
    primary: &Primary,
    sweep: &RetentionSweep,
    project: &str,
    next: &mut Sweep,
    due: Vec<DueTicket>,
) -> Result<Option<Error>, Error> {
    let ctx = Turn {
        primary,
        sweep,
        project,
    };
    next.tickets_complete = due.len() <= 4;
    let turn_due: Vec<_> = due.into_iter().take(4).collect();
    if turn_due.is_empty() {
        return Ok(None);
    }
    let Some(first_purge_idx) = turn_due.iter().position(|t| !t.done_evidence) else {
        return run_no_scan(&ctx, next, &turn_due, &HashSet::new()).await;
    };
    let leading_err =
        match run_no_scan_prefix(&ctx, next, &turn_due[..first_purge_idx], &HashSet::new()).await {
            ControlFlow::Break(error) => return Ok(Some(error)),
            ControlFlow::Continue(error) => error,
        };
    scan_purge_tail(&ctx, next, &turn_due[first_purge_idx..], leading_err).await
}

async fn scan_purge_tail(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    tail: &[DueTicket],
    leading_err: Option<Error>,
) -> Result<Option<Error>, Error> {
    let purge_ids: Vec<String> = tail
        .iter()
        .filter(|t| !t.done_evidence)
        .map(|t| t.id.clone())
        .collect();
    let batch =
        match precheck_purge_batch(ctx.primary, ctx.project, &purge_ids, 4, BATCH_MAX_KEYS).await {
            Ok(batch) => batch,
            Err(error) => {
                let err = settle_scan_error(ctx, next, &tail[0].id, None, error).await;
                return Ok(Some(err));
            }
        };
    if batch.ready.is_empty() {
        let err = run_no_scan(ctx, next, tail, &batch.blocked).await?;
        return Ok(err.or(leading_err));
    }
    let first_idx = tail
        .iter()
        .position(|t| t.id == batch.ready[0].task_id)
        .unwrap_or(0);
    let prefix_err = match run_no_scan_prefix(ctx, next, &tail[..first_idx], &batch.blocked).await {
        ControlFlow::Break(error) => return Ok(Some(error)),
        ControlFlow::Continue(error) => error.or(leading_err),
    };
    let rest = &tail[first_idx..];
    let Some(prepared) = prepare_scan(ctx, next, &batch.ready).await else {
        return Ok(prefix_err);
    };
    match prepared {
        Ok(active) => {
            let err = run_with_scan(ctx, next, rest, &batch, active).await?;
            Ok(err.or(prefix_err))
        }
        Err(error) => Ok(Some(error)),
    }
}

async fn prepare_scan(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_ready: &[ReadyPurgeTicket],
) -> PrepOutcome {
    let first = &turn_ready[0];
    let mut active = match ctx.sweep.take_matching(ctx.project, first).await {
        Some(existing) => existing,
        None => match build_scan(ctx, turn_ready, BATCH_MAX_KEYS).await {
            Ok(scan) => scan,
            Err(error) => {
                return Some(Err(settle_scan_error(
                    ctx,
                    next,
                    &first.task_id,
                    None,
                    error,
                )
                .await));
            }
        },
    };
    for rebuild in 0..2 {
        match prepare_scan_pass(ctx, next, turn_ready, active, rebuild).await {
            ControlFlow::Break(done) => return done,
            ControlFlow::Continue(rebuilt) => active = rebuilt,
        }
    }
    None
}

type PrepOutcome = Option<Result<ActiveProjectScan, Error>>;

async fn prepare_scan_pass(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_ready: &[ReadyPurgeTicket],
    mut active: ActiveProjectScan,
    rebuild: usize,
) -> ControlFlow<PrepOutcome, ActiveProjectScan> {
    let first = &turn_ready[0];
    match advance_scan(ctx, next, first, &mut active).await {
        ScanStep::Ready => {}
        ScanStep::Yielded => {
            ctx.sweep.store_scan(active).await;
            return ControlFlow::Break(None);
        }
        ScanStep::Failed(error) => return ControlFlow::Break(Some(Err(error))),
    }
    if !active.needs_catch_up {
        return ControlFlow::Break(Some(Ok(active)));
    }
    match catch_up_scan(ctx.primary, &mut active).await {
        Ok(true) => {
            active.needs_catch_up = false;
            ControlFlow::Break(Some(Ok(active)))
        }
        Ok(false) if rebuild == 0 => match build_scan(ctx, turn_ready, BATCH_MAX_KEYS).await {
            Ok(scan) => ControlFlow::Continue(scan),
            Err(error) => ControlFlow::Break(Some(Err(settle_scan_error(
                ctx,
                next,
                &first.task_id,
                None,
                error,
            )
            .await))),
        },
        Ok(false) => {
            next.tickets_complete = false;
            ControlFlow::Break(None)
        }
        Err(error) => {
            let err = settle_scan_error(ctx, next, &first.task_id, Some(&mut active), error).await;
            ControlFlow::Break(Some(Err(err)))
        }
    }
}

async fn advance_scan(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    first: &ReadyPurgeTicket,
    active: &mut ActiveProjectScan,
) -> ScanStep {
    if active.receipts.finished() {
        return ScanStep::Ready;
    }
    let started_earlier = active.needs_catch_up;
    let slice_start = Instant::now();
    let mut units_done = 0_usize;
    while !active.receipts.finished() {
        if let Some(step) = advance_scan_unit(
            ctx,
            next,
            first,
            active,
            (started_earlier, slice_start, &mut units_done),
        )
        .await
        {
            return step;
        }
    }
    ScanStep::Ready
}

async fn advance_scan_unit(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    first: &ReadyPurgeTicket,
    active: &mut ActiveProjectScan,
    (started_earlier, slice_start, units_done): (bool, Instant, &mut usize),
) -> Option<ScanStep> {
    let done = match run_one_scan_unit(ctx.primary, active).await {
        Ok(done) => done,
        Err(error) => {
            let progress = (*units_done > 0, started_earlier);
            return Some(handle_step_error(ctx, next, first, active, progress, error).await);
        }
    };
    *units_done += 1;
    if done {
        active.needs_catch_up = started_earlier;
        return Some(ScanStep::Ready);
    }
    if slice_start.elapsed() >= TURN_SLICE {
        active.needs_catch_up = true;
        next.tickets_complete = false;
        return Some(ScanStep::Yielded);
    }
    None
}

async fn run_one_scan_unit(
    primary: &Primary,
    active: &mut ActiveProjectScan,
) -> Result<bool, Error> {
    let (mut snap, _) = primary.begin(Lane::Snapshot).await?;
    let done = active.receipts.step_unit(&mut snap).await?;
    snap.commit().await?;
    Ok(done)
}

async fn handle_step_error(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    first: &ReadyPurgeTicket,
    active: &mut ActiveProjectScan,
    (made_progress, started_earlier): (bool, bool),
    error: Error,
) -> ScanStep {
    next.tickets_complete = false;
    if error.sqlstate() != Some("57014") {
        let keep = (made_progress || started_earlier).then_some(active);
        let err = settle_scan_error(ctx, next, &first.task_id, keep, error).await;
        return ScanStep::Failed(err);
    }
    if active.receipts.note_timeout(made_progress) {
        ctx.sweep.clear_lock_streak().await;
        next.ticket = Some(first.task_id.clone());
        return ScanStep::Failed(error);
    }
    active.needs_catch_up = true;
    ctx.sweep.store_scan(take_placeholder(active)).await;
    ScanStep::Failed(error)
}
