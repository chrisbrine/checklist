//! Cross-ticket and cross-turn shared receipt sweep cache (CL-888).

mod drive;
mod state;
#[cfg(test)]
mod tests;

pub use state::RetentionSweep;

use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::maintenance::Sweep;
use checklist_store_records_service::retention_records::{
    PURGE_LIMIT, PurgeReceiptScan, ReadyPurgeTicket, TicketTarget, due_tickets,
    precheck_purge_batch, prescan_shared_previews, purge_lookahead_tickets,
};
use drive::{run_no_scan, run_with_scan};
use state::{ActiveProjectScan, ScanStep, catch_up_scan, take_placeholder};
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

const LOOKAHEAD_SECS: i64 = 24 * 3600;
const LOOKAHEAD_FETCH: i64 = 256;
const BATCH_MAX_TICKETS: usize = 128;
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
    let ctx = Turn {
        primary,
        sweep,
        project,
    };
    let due = due_tickets(primary, project, next.ticket.as_deref()).await?;
    next.tickets_complete = due.len() <= 4;
    let turn_due: Vec<_> = due.into_iter().take(4).collect();
    if turn_due.is_empty() {
        return Ok(None);
    }
    let purge_ids: Vec<String> = turn_due
        .iter()
        .filter(|t| !t.done_evidence)
        .map(|t| t.id.clone())
        .collect();
    if purge_ids.is_empty() {
        return run_no_scan(&ctx, next, &turn_due, &HashSet::new()).await;
    }
    let batch = precheck_purge_batch(primary, project, &purge_ids, 4, BATCH_MAX_KEYS).await?;
    if batch.ready.is_empty() {
        return run_no_scan(&ctx, next, &turn_due, &batch.blocked).await;
    }
    let Some(prepared) = prepare_scan(&ctx, next, &batch.ready).await? else {
        return Ok(None);
    };
    match prepared {
        Ok(active) => run_with_scan(&ctx, next, &turn_due, &batch, active).await,
        Err(error) => Ok(Some(error)),
    }
}

async fn prepare_scan(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_ready: &[ReadyPurgeTicket],
) -> Result<Option<Result<ActiveProjectScan, Error>>, Error> {
    let first = &turn_ready[0];
    let mut active = match ctx.sweep.take_matching(ctx.project, first).await {
        Some(existing) => existing,
        None => build_scan(ctx, turn_ready).await?,
    };
    for rebuild in 0..2 {
        match prepare_scan_pass(ctx, next, turn_ready, active, rebuild).await? {
            ControlFlow::Break(done) => return Ok(done),
            ControlFlow::Continue(rebuilt) => active = rebuilt,
        }
    }
    Ok(None)
}

type PrepOutcome = Option<Result<ActiveProjectScan, Error>>;

async fn prepare_scan_pass(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_ready: &[ReadyPurgeTicket],
    mut active: ActiveProjectScan,
    rebuild: usize,
) -> Result<ControlFlow<PrepOutcome, ActiveProjectScan>, Error> {
    match advance_scan(ctx, next, &turn_ready[0], &mut active).await? {
        ScanStep::Ready => {}
        ScanStep::Yielded => {
            ctx.sweep.store_scan(active).await;
            return Ok(ControlFlow::Break(None));
        }
        ScanStep::Failed(error) => return Ok(ControlFlow::Break(Some(Err(error)))),
    }
    if !active.needs_catch_up {
        return Ok(ControlFlow::Break(Some(Ok(active))));
    }
    match catch_up_scan(ctx.primary, &mut active).await {
        Ok(true) => {
            active.needs_catch_up = false;
            Ok(ControlFlow::Break(Some(Ok(active))))
        }
        Ok(false) if rebuild == 0 => Ok(ControlFlow::Continue(build_scan(ctx, turn_ready).await?)),
        Ok(false) => {
            next.tickets_complete = false;
            Ok(ControlFlow::Break(None))
        }
        Err(error) => {
            next.tickets_complete = false;
            Ok(ControlFlow::Break(Some(Err(error))))
        }
    }
}

async fn build_scan(
    ctx: &Turn<'_>,
    turn_ready: &[ReadyPurgeTicket],
) -> Result<ActiveProjectScan, Error> {
    let lookahead =
        purge_lookahead_tickets(ctx.primary, ctx.project, LOOKAHEAD_SECS, LOOKAHEAD_FETCH).await?;
    let existing: HashSet<&str> = turn_ready.iter().map(|t| t.task_id.as_str()).collect();
    let extra_ids: Vec<String> = lookahead
        .into_iter()
        .filter(|id| !existing.contains(id.as_str()))
        .collect();
    let mut targets = Vec::with_capacity(turn_ready.len() + extra_ids.len());
    let mut preview_targets = HashSet::new();
    let mut total_keys = 0_usize;
    for t in turn_ready {
        total_keys = total_keys.saturating_add(t.keys.len());
        preview_targets.extend(t.preview_targets.iter().cloned());
        targets.push(TicketTarget {
            task_id: t.task_id.clone(),
            keys: t.keys.clone(),
        });
    }
    let room = (
        BATCH_MAX_TICKETS.saturating_sub(targets.len()),
        BATCH_MAX_KEYS.saturating_sub(total_keys),
    );
    append_lookahead_targets(ctx, &extra_ids, &mut targets, &mut preview_targets, room).await?;
    let previews = prescan_shared_previews(ctx.primary, preview_targets).await?;
    Ok(ActiveProjectScan {
        project: ctx.project.to_owned(),
        receipts: PurgeReceiptScan::new(ctx.project.to_owned(), targets, PURGE_LIMIT),
        previews,
        needs_catch_up: false,
    })
}

async fn append_lookahead_targets(
    ctx: &Turn<'_>,
    extra_ids: &[String],
    targets: &mut Vec<TicketTarget>,
    preview_targets: &mut HashSet<String>,
    (room_tickets, room_keys): (usize, usize),
) -> Result<(), Error> {
    if extra_ids.is_empty() || room_tickets == 0 || room_keys == 0 {
        return Ok(());
    }
    let extra =
        precheck_purge_batch(ctx.primary, ctx.project, extra_ids, room_tickets, room_keys).await?;
    for t in extra.ready {
        preview_targets.extend(t.preview_targets);
        targets.push(TicketTarget {
            task_id: t.task_id,
            keys: t.keys,
        });
    }
    Ok(())
}

async fn advance_scan(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    first: &ReadyPurgeTicket,
    active: &mut ActiveProjectScan,
) -> Result<ScanStep, Error> {
    if active.receipts.finished() {
        return Ok(ScanStep::Ready);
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
        .await?
        {
            return Ok(step);
        }
    }
    Ok(ScanStep::Ready)
}

async fn advance_scan_unit(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    first: &ReadyPurgeTicket,
    active: &mut ActiveProjectScan,
    (started_earlier, slice_start, units_done): (bool, Instant, &mut usize),
) -> Result<Option<ScanStep>, Error> {
    let (mut snap, _) = ctx.primary.begin(Lane::Snapshot).await?;
    let done = match active.receipts.step_unit(&mut snap).await {
        Ok(done) => done,
        Err(error) => {
            drop(snap);
            let step = handle_step_error(ctx, next, first, active, *units_done > 0, error).await?;
            return Ok(Some(step));
        }
    };
    snap.commit().await?;
    *units_done += 1;
    if done {
        active.needs_catch_up = started_earlier;
        return Ok(Some(ScanStep::Ready));
    }
    if slice_start.elapsed() >= TURN_SLICE {
        active.needs_catch_up = true;
        next.tickets_complete = false;
        return Ok(Some(ScanStep::Yielded));
    }
    Ok(None)
}

async fn handle_step_error(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    first: &ReadyPurgeTicket,
    active: &mut ActiveProjectScan,
    made_progress: bool,
    error: Error,
) -> Result<ScanStep, Error> {
    next.tickets_complete = false;
    if error.sqlstate() != Some("57014") {
        if made_progress {
            active.needs_catch_up = true;
            ctx.sweep.store_scan(take_placeholder(active)).await;
        }
        return Ok(ScanStep::Failed(error));
    }
    if active.receipts.note_timeout(made_progress) {
        ctx.sweep.clear_lock_streak().await;
        next.ticket = Some(first.task_id.clone());
        return Ok(ScanStep::Failed(error));
    }
    active.needs_catch_up = true;
    ctx.sweep.store_scan(take_placeholder(active)).await;
    Ok(ScanStep::Failed(error))
}
